//! B4 笔记远程 API（契约②③④）：blob 图片上传/拉取、版本历史、硬删。
//!
//! 设备面凭据复用同步通道（`SyncConfig`，Bearer instance_token）；未配对时
//! 命令返回一句原因。核心逻辑拆为接 `&SyncConfig` 的纯函数便于单测，
//! tauri command 属性只加在各命令函数上，本模块其余为配置推导与薄包装。
//! （doc 注释里不写属性字面量：contract.test.ts 的合同扫描会把注释中的
//! 属性误认成命令起点，导致漂移误报。）
//!
//! 端点（b4-server 定案）：
//! - `PUT/GET /api/sync/blobs/{sha256}`（图片上传带 `?image=1` 魔数门槛）
//! - `GET /api/notes/{id}/versions` → `{versions:[…]}` rev 降序（不带正文）
//! - `GET /api/notes/{id}/versions/{rev}` → 单版含 `content`（秒级 createdAt）
//! - `POST /api/notes/{id}/versions/{rev}/restore` `{baseRev}` → CAS，
//!   成功 `{rev,updatedAt}`；恢复后 PC 只 pull（⛔ 不动本地 revs）
//! - `DELETE /api/notes/{id}?hard=1` → `{ok:true}`；404 按已删幂等

use std::path::{Path, PathBuf};

use tauri::AppHandle;

use crate::error::{Error, Result};
use crate::notes::commands::vault_root;
use crate::notes::library::{restored_name, trash_path};
use crate::sync::remote::{
    blob_image_ext, client, encode_segments, fetch_blob_bytes, find_blob_asset, load_state,
    save_state, sha_hex, store_blob_asset, sync_id_for, upload_blob_image, SyncConfig, SyncKind,
    HTTP_TIMEOUT,
};

/// 图片上限（与服务端 blob 通道 16MiB 对齐）。
const IMAGE_CAP: usize = 16 * 1024 * 1024;

fn config_from_app(app: &AppHandle) -> Result<SyncConfig> {
    let settings = crate::settings_snapshot(app)?;
    let dsh_home = crate::harness::dsh_home(app, &settings);
    SyncConfig::from_settings(&settings, dsh_home)
        .ok_or_else(|| Error::Notes("未配对远程服务".to_owned()))
}

/// sha256 校验（64 位 hex，归一小写）。
fn validate_sha(sha: &str) -> Result<String> {
    let lower = sha.trim().to_ascii_lowercase();
    if lower.len() == 64 && lower.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(lower)
    } else {
        Err(Error::Notes("非法 blob 引用".to_owned()))
    }
}

/// 笔记的同步 id：经 note_names 反查；从未同步过 → 一句原因。
fn note_sync_id(cfg: &SyncConfig, path: &str) -> Result<String> {
    let state = load_state(cfg);
    let rel = path.replace('\\', "/");
    let id = sync_id_for(&state, SyncKind::Note, &rel);
    if state.revs.contains_key(&id) {
        Ok(id)
    } else {
        Err(Error::Notes("该笔记尚未同步到远程".to_owned()))
    }
}

// ---------------------------------------------------------------------------
// 契约②：图片 blob
// ---------------------------------------------------------------------------

/// 上传图片：魔数预检 → sha256 → `PUT ?image=1`（服务端去重）→ 本地缓存。
pub(crate) async fn upload_image_core(
    cfg: &SyncConfig,
    root: &Path,
    bytes: &[u8],
) -> Result<String> {
    if bytes.is_empty() {
        return Err(Error::Notes("图片内容为空".to_owned()));
    }
    if bytes.len() > IMAGE_CAP {
        return Err(Error::Notes("图片超过 16MiB 上限".to_owned()));
    }
    if blob_image_ext(bytes) == "bin" {
        return Err(Error::Notes("仅支持 png/jpeg/gif/webp 图片".to_owned()));
    }
    let sha = sha_hex(bytes);
    upload_blob_image(cfg, &sha, bytes).await?;
    // 本地缓存 best-effort：预览离线可看；失败不影响上传结果。
    let _ = store_blob_asset(root, &sha, bytes);
    Ok(sha)
}

/// 粘贴/拖拽图片上传，返回 sha256（正文插 `qx-blob:<sha>` 引用）。
#[tauri::command]
pub async fn notes_upload_blob(
    app: AppHandle,
    vault: String,
    name: String,
    bytes: Vec<u8>,
) -> Result<String> {
    let _ = name; // 文件名不参与落点（sha 定名去重）
    let cfg = config_from_app(&app)?;
    let root = vault_root(&vault)?;
    upload_image_core(&cfg, &root, &bytes).await
}

/// 拉取 blob 字节：本地 assets/ 缓存优先，未命中走远端并缓存。
pub(crate) async fn fetch_blob_core(
    cfg: Option<&SyncConfig>,
    root: &Path,
    sha: &str,
) -> Result<Vec<u8>> {
    let sha = validate_sha(sha)?;
    if let Some(path) = find_blob_asset(root, &sha) {
        return std::fs::read(&path)
            .map_err(|cause| Error::Notes(format!("读图片缓存失败：{cause}")));
    }
    let cfg = cfg.ok_or_else(|| Error::Notes("未配对远程服务".to_owned()))?;
    let bytes = fetch_blob_bytes(cfg, &sha).await?;
    let _ = store_blob_asset(root, &sha, &bytes);
    Ok(bytes)
}

/// 预览侧解析 `qx-blob:<sha>` 引用 → 字节（前端转 data-URL）。
#[tauri::command]
pub async fn notes_fetch_blob(app: AppHandle, vault: String, sha: String) -> Result<Vec<u8>> {
    let root = vault_root(&vault)?;
    let cfg = config_from_app(&app).ok();
    fetch_blob_core(cfg.as_ref(), &root, &sha).await
}

// ---------------------------------------------------------------------------
// 契约③：版本历史
// ---------------------------------------------------------------------------

/// 版本列表（rev=None）或单版详情（rev=Some，含正文）——透传服务端 JSON。
pub(crate) async fn versions_core(
    cfg: &SyncConfig,
    id: &str,
    rev: Option<u64>,
) -> Result<serde_json::Value> {
    let url = match rev {
        None => format!(
            "{}/api/notes/{}/versions",
            cfg.api_base,
            encode_segments(id)
        ),
        Some(rev) => format!(
            "{}/api/notes/{}/versions/{rev}",
            cfg.api_base,
            encode_segments(id)
        ),
    };
    let resp = client()
        .get(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|cause| Error::Notes(format!("版本历史请求失败：{cause}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(Error::Notes(format!(
            "版本历史获取失败（HTTP {}）",
            status.as_u16()
        )));
    }
    resp.json::<serde_json::Value>()
        .await
        .map_err(|cause| Error::Notes(format!("版本历史解析失败：{cause}")))
}

/// 版本历史：rev 缺省=列表，Some=单版详情（两版对照用）。
/// `vault` 保留为 IPC 契约参数（前端仍传 vault），路径改由应用配置推导，故此处未用。
#[allow(unused_variables)]
#[tauri::command]
pub async fn notes_versions(
    app: AppHandle,
    vault: String,
    path: String,
    rev: Option<u64>,
) -> Result<serde_json::Value> {
    let cfg = config_from_app(&app)?;
    let id = note_sync_id(&cfg, &path)?;
    versions_core(&cfg, &id, rev).await
}

/// 恢复目标版：baseRev=本地已知 rev（CAS）；成功返回 `{rev,updatedAt}`。
/// ⛔ 不推进本地 revs——前端随后触发 sync_remote_now，经 pull 走既有
/// CAS/冲突流程落盘（恢复=新 rev）。
pub(crate) async fn restore_core(
    cfg: &SyncConfig,
    id: &str,
    rev: u64,
) -> Result<serde_json::Value> {
    let state = load_state(cfg);
    let base = state.revs.get(id).copied();
    let url = format!(
        "{}/api/notes/{}/versions/{rev}/restore",
        cfg.api_base,
        encode_segments(id)
    );
    let resp = client()
        .post(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .json(&serde_json::json!({ "baseRev": base }))
        .send()
        .await
        .map_err(|cause| Error::Notes(format!("版本恢复请求失败：{cause}")))?;
    let status = resp.status().as_u16();
    if status == 409 {
        return Err(Error::Notes(
            "恢复冲突：笔记已被其它端修改，请先同步".to_owned(),
        ));
    }
    if status != 200 {
        return Err(Error::Notes(format!("版本恢复失败（HTTP {status}）")));
    }
    resp.json::<serde_json::Value>()
        .await
        .map_err(|cause| Error::Notes(format!("版本恢复响应解析失败：{cause}")))
}

/// 恢复历史版本（新 rev，走既有同步 CAS/冲突流程）。
/// `vault` 保留为 IPC 契约参数（前端仍传 vault），路径改由应用配置推导，故此处未用。
#[allow(unused_variables)]
#[tauri::command]
pub async fn notes_restore_version(
    app: AppHandle,
    vault: String,
    path: String,
    rev: u64,
) -> Result<serde_json::Value> {
    let cfg = config_from_app(&app)?;
    let id = note_sync_id(&cfg, &path)?;
    restore_core(&cfg, &id, rev).await
}

// ---------------------------------------------------------------------------
// 契约④：硬删
// ---------------------------------------------------------------------------

/// 远程硬删：`DELETE ?hard=1`；404 按已删幂等，其它失败保留本地。
pub(crate) async fn hard_delete_core(cfg: &SyncConfig, id: &str) -> Result<()> {
    let url = format!("{}/api/notes/{}?hard=1", cfg.api_base, encode_segments(id));
    let resp = client()
        .delete(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|cause| Error::Notes(format!("远程硬删请求失败：{cause}")))?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(()); // 服务端已无此行：按已删处理
    }
    if status != 200 {
        return Err(Error::Notes(format!("远程硬删失败（HTTP {status}）")));
    }
    Ok(())
}

/// 回收站「彻底删除」：先远程硬删（已同步过且已配对），成功后本地移除。
/// 未配对/从未同步过 → 仅本地删除（与既有 purge 语义一致）。
/// 清 revs/fingerprints 但保留 note_names：pull 硬删墓碑经映射解析落点，
/// 连带清 .trash 同名备份；重拉不带回。
#[tauri::command]
pub async fn notes_hard_delete(app: AppHandle, vault: String, path: String) -> Result<()> {
    let file: PathBuf = trash_path(&vault, &path)?;
    let name = file
        .file_name()
        .map(|text| text.to_string_lossy().into_owned())
        .unwrap_or_else(|| "note.md".to_owned());
    let original = restored_name(&name);
    if let Ok(cfg) = config_from_app(&app) {
        let state = load_state(&cfg);
        let id = sync_id_for(&state, SyncKind::Note, &original);
        if state.revs.contains_key(&id) {
            hard_delete_core(&cfg, &id).await?;
            let mut state = load_state(&cfg);
            state.revs.remove(&id);
            state.fingerprints.remove(&id);
            let _ = save_state(&cfg, &state);
        }
    }
    std::fs::remove_file(&file).map_err(|cause| Error::Notes(format!("彻底删除失败：{cause}")))
}

// ---------------------------------------------------------------------------
// 测试：独立 axum mock（versions/restore/hard/blobs）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::{Path as AxPath, Query, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post, put};
    use axum::{Json, Router};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::{Arc, Mutex};

    use crate::sync::remote::{run_once, SyncState};

    #[derive(Clone, serde::Serialize)]
    struct VersionRow {
        rev: u64,
        title: String,
        tags: Vec<String>,
        folder: String,
        #[serde(rename = "contentHash")]
        content_hash: String,
        /// Unix 秒（服务端定案口径）。
        #[serde(rename = "createdAt")]
        created_at: i64,
        /// 列表不带正文；详情物化（空正文 null）。
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    }

    struct ApiMock {
        /// id → (正文, 当前 rev)。
        notes: Mutex<BTreeMap<String, (String, u64)>>,
        /// id → 版本快照（rev 升序存，响应降序出）。
        versions: Mutex<BTreeMap<String, Vec<VersionRow>>>,
        blobs: Mutex<BTreeMap<String, Vec<u8>>>,
        /// changes log（硬删墓碑传播用）：(id, rev, purged)。
        log: Mutex<Vec<(String, u64, bool)>>,
    }

    type Shared = Arc<ApiMock>;

    async fn versions_list(State(mock): State<Shared>, AxPath(id): AxPath<String>) -> Response {
        let guard = mock.versions.lock().unwrap();
        let Some(rows) = guard.get(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let list: Vec<serde_json::Value> = rows
            .iter()
            .rev()
            .map(|row| {
                let mut value = serde_json::to_value(row).unwrap();
                value.as_object_mut().unwrap().remove("content");
                value
            })
            .collect();
        Json(serde_json::json!({ "versions": list })).into_response()
    }

    async fn version_detail(
        State(mock): State<Shared>,
        AxPath((id, rev)): AxPath<(String, u64)>,
    ) -> Response {
        let guard = mock.versions.lock().unwrap();
        let row = guard
            .get(&id)
            .and_then(|rows| rows.iter().find(|row| row.rev == rev));
        match row {
            Some(row) => Json(serde_json::to_value(row).unwrap()).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn restore(
        State(mock): State<Shared>,
        AxPath((id, rev)): AxPath<(String, u64)>,
        Json(payload): Json<serde_json::Value>,
    ) -> Response {
        let target = mock
            .versions
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|rows| rows.iter().find(|row| row.rev == rev))
            .cloned();
        let Some(target) = target else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let mut notes = mock.notes.lock().unwrap();
        let cur_rev = notes.get(&id).map(|(_, rev)| *rev).unwrap_or(0);
        if let Some(base) = payload["baseRev"].as_u64() {
            if base != cur_rev {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "conflict",
                        "current": { "rev": cur_rev }
                    })),
                )
                    .into_response();
            }
        }
        let new_rev = cur_rev + 1;
        let body = target.content.clone().unwrap_or_default();
        notes.insert(id.clone(), (body, new_rev));
        mock.log.lock().unwrap().push((id, new_rev, false));
        Json(serde_json::json!({ "rev": new_rev, "updatedAt": 1_763_000_000_i64 })).into_response()
    }

    async fn delete_note(
        State(mock): State<Shared>,
        AxPath(id): AxPath<String>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Response {
        let hard = query.get("hard").map(|v| v == "1").unwrap_or(false);
        let mut notes = mock.notes.lock().unwrap();
        let Some((_, cur_rev)) = notes.get(&id).cloned() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        notes.remove(&id);
        drop(notes);
        if hard {
            mock.versions.lock().unwrap().remove(&id);
        }
        mock.log.lock().unwrap().push((id, cur_rev + 1, hard));
        Json(serde_json::json!({ "ok": true })).into_response()
    }

    /// 同步推送通道（run_once 首推建立状态用）：CAS + 记 log。
    async fn put_note(
        State(mock): State<Shared>,
        AxPath(id): AxPath<String>,
        Json(payload): Json<serde_json::Value>,
    ) -> Response {
        let mut notes = mock.notes.lock().unwrap();
        let cur_rev = notes.get(&id).map(|(_, rev)| *rev).unwrap_or(0);
        let Some(base) = payload["baseRev"].as_u64() else {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": "baseRev required" })),
            )
                .into_response();
        };
        if base != cur_rev {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "conflict",
                    "current": { "rev": cur_rev }
                })),
            )
                .into_response();
        }
        let body = payload["body"].as_str().unwrap_or_default().to_owned();
        let new_rev = cur_rev + 1;
        notes.insert(id.clone(), (body, new_rev));
        mock.log.lock().unwrap().push((id, new_rev, false));
        Json(serde_json::json!({ "rev": new_rev })).into_response()
    }

    async fn changes(State(mock): State<Shared>) -> Response {
        let notes = mock.notes.lock().unwrap();
        let log = mock.log.lock().unwrap();
        let mut max_rev = 0_u64;
        let changes: Vec<serde_json::Value> = log
            .iter()
            .map(|(id, rev, purged)| {
                max_rev = max_rev.max(*rev);
                let body = notes.get(id).map(|(body, _)| body.clone());
                serde_json::json!({
                    "kind": "note",
                    "id": id,
                    "title": if *purged { "" } else { "标题" },
                    "tags": "[]",
                    "folder": "",
                    "pinned": false,
                    "purged": purged,
                    "deleted": body.is_none(),
                    "rev": rev,
                    "contentHash": "",
                    "content": body,
                })
            })
            .collect();
        Json(serde_json::json!({ "changes": changes, "cursor": max_rev })).into_response()
    }

    async fn blob_get(State(mock): State<Shared>, AxPath(sha): AxPath<String>) -> Response {
        match mock.blobs.lock().unwrap().get(&sha) {
            Some(bytes) => (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
                bytes.clone(),
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn blob_put(
        State(mock): State<Shared>,
        AxPath(sha): AxPath<String>,
        Query(query): Query<HashMap<String, String>>,
        body: Bytes,
    ) -> Response {
        if sha_hex(&body) != sha {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "hash mismatch" })),
            )
                .into_response();
        }
        if query.get("image").map(|v| v == "1").unwrap_or(false) && blob_image_ext(&body) == "bin" {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "not an image" })),
            )
                .into_response();
        }
        mock.blobs
            .lock()
            .unwrap()
            .entry(sha)
            .or_insert_with(|| body.to_vec());
        Json(serde_json::json!({ "ok": true })).into_response()
    }

    async fn spawn_mock() -> (String, Shared) {
        let mock: Shared = Arc::new(ApiMock {
            notes: Mutex::new(BTreeMap::new()),
            versions: Mutex::new(BTreeMap::new()),
            blobs: Mutex::new(BTreeMap::new()),
            log: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/api/notes/{id}/versions", get(versions_list))
            .route("/api/notes/{id}/versions/{rev}", get(version_detail))
            .route("/api/notes/{id}/versions/{rev}/restore", post(restore))
            .route("/api/notes/{id}", put(put_note).delete(delete_note))
            .route("/api/sync/changes", get(changes))
            .route("/api/sync/blobs/{sha}", get(blob_get).put(blob_put))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), mock)
    }

    fn test_cfg(base: &str, vault: &Path) -> SyncConfig {
        SyncConfig {
            api_base: base.to_owned(),
            instance_token: "itok".to_owned(),
            vault: vault.to_path_buf(),
            dsh_home: vault.join("dsh"),
        }
    }

    fn temp_vault(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-notes-api-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_version(mock: &ApiMock, id: &str, rev: u64, content: &str) {
        mock.versions
            .lock()
            .unwrap()
            .entry(id.to_owned())
            .or_default()
            .push(VersionRow {
                rev,
                title: "标题".to_owned(),
                tags: vec!["t".to_owned()],
                folder: "工作".to_owned(),
                content_hash: sha_hex(content.as_bytes()),
                created_at: 1_763_000_000 + rev as i64,
                content: if content.is_empty() {
                    None
                } else {
                    Some(content.to_owned())
                },
            });
    }

    /// 图片上传：sha 返回 + 本地缓存 + 魔数预检（SVG 拒）+ 空/超限拒。
    #[tokio::test]
    async fn 图片上传_sha与缓存与魔数预检() {
        let (base, mock) = spawn_mock().await;
        let vault = temp_vault("upload");
        let cfg = test_cfg(&base, &vault);
        let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 7];
        let sha = upload_image_core(&cfg, &vault, &png)
            .await
            .expect("png 上传");
        assert_eq!(sha, sha_hex(&png));
        assert!(mock.blobs.lock().unwrap().contains_key(&sha));
        assert_eq!(
            find_blob_asset(&vault, &sha).expect("本地缓存应落 assets/"),
            vault.join(format!("assets/blob-{sha}.png"))
        );
        // 缓存优先：删掉远端也能取回。
        mock.blobs.lock().unwrap().clear();
        let got = fetch_blob_core(Some(&cfg), &vault, &sha).await.unwrap();
        assert_eq!(got, png);
        // 未缓存 + 未配对 → 一句原因。
        let other = "f".repeat(64);
        let err = fetch_blob_core(None, &vault, &other).await.unwrap_err();
        assert!(err.to_string().contains("未配对"));
        // 魔数预检：SVG/文本本地即拒（不发请求）。
        assert!(upload_image_core(&cfg, &vault, b"<svg></svg>")
            .await
            .is_err());
        assert!(upload_image_core(&cfg, &vault, &[]).await.is_err());
        assert!(validate_sha("xyz").is_err());
        assert_eq!(validate_sha(&"A".repeat(64)).unwrap(), "a".repeat(64));
        let _ = std::fs::remove_dir_all(&vault);
    }

    /// 版本列表 rev 降序不带正文；单版详情含正文；createdAt 秒级透传。
    #[tokio::test]
    async fn 版本列表与单版详情() {
        let (base, mock) = spawn_mock().await;
        let vault = temp_vault("versions");
        let cfg = test_cfg(&base, &vault);
        seed_version(&mock, "n.md", 1, "第一版\n");
        seed_version(&mock, "n.md", 2, "第二版\n");
        let list = versions_core(&cfg, "n.md", None).await.unwrap();
        let rows = list["versions"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["rev"], 2, "rev 降序");
        assert!(rows[0].get("content").is_none(), "列表不带正文");
        assert_eq!(rows[0]["folder"], "工作");
        assert_eq!(rows[0]["createdAt"], 1_763_000_002_i64, "秒级口径");
        let detail = versions_core(&cfg, "n.md", Some(1)).await.unwrap();
        assert_eq!(detail["content"], "第一版\n");
        assert_eq!(detail["rev"], 1);
        let _ = std::fs::remove_dir_all(&vault);
    }

    /// 恢复 CAS：基准一致→新 rev；基准落后→409 一句原因；本地 revs 不被动。
    #[tokio::test]
    async fn 恢复cas与本地revs不动() {
        let (base, mock) = spawn_mock().await;
        let vault = temp_vault("restore");
        let cfg = test_cfg(&base, &vault);
        mock.notes
            .lock()
            .unwrap()
            .insert("n.md".to_owned(), ("当前\n".to_owned(), 5));
        seed_version(&mock, "n.md", 3, "旧版\n");
        let mut state = SyncState::default();
        state.revs.insert("n.md".to_owned(), 5);
        save_state(&cfg, &state).unwrap();

        let ok = restore_core(&cfg, "n.md", 3).await.expect("基准一致应成功");
        assert_eq!(ok["rev"], 6, "恢复=新 rev");
        assert_eq!(
            load_state(&cfg).revs.get("n.md"),
            Some(&5),
            "restore 不得推进本地 revs（交给 pull 收敛）"
        );
        // 基准落后（模拟其它端已改）：state 仍 5，服务端已 6 → 409。
        let err = restore_core(&cfg, "n.md", 3).await.unwrap_err();
        assert!(err.to_string().contains("冲突"), "409 应给一句原因：{err}");
        let _ = std::fs::remove_dir_all(&vault);
    }

    /// 硬删：远端真删 + 本地移除 + 清 revs/fp；pull 墓碑收敛后重拉不带回。
    #[tokio::test]
    async fn 硬删_远端真删与墓碑收敛() {
        let (base, mock) = spawn_mock().await;
        let vault = temp_vault("hard");
        let cfg = test_cfg(&base, &vault);
        // 经同步通道建立状态（首推）。
        std::fs::write(
            vault.join("n.md"),
            "---\ntitle: 标题\ntags: []\n---\n\n正文\n",
        )
        .unwrap();
        run_once(&cfg).await.expect("首推");
        assert!(mock.notes.lock().unwrap().contains_key("n.md"));

        hard_delete_core(&cfg, "n.md").await.expect("硬删");
        assert!(!mock.notes.lock().unwrap().contains_key("n.md"));
        // 404 幂等。
        hard_delete_core(&cfg, "n.md").await.expect("已删幂等");
        // 命令侧的本地清理口径：清 revs/fp、保留 note_names。
        let mut state = load_state(&cfg);
        state.revs.remove("n.md");
        state.fingerprints.remove("n.md");
        save_state(&cfg, &state).unwrap();
        std::fs::remove_file(vault.join("n.md")).unwrap();

        // pull 硬删墓碑（purged=true）：本地已删→零动作，不复活。
        let report = run_once(&cfg).await.expect("拉墓碑");
        assert_eq!(report.pulled, 0);
        assert!(!vault.join("n.md").exists(), "重拉不带回");
        let _ = std::fs::remove_dir_all(&vault);
    }

    /// 未同步过的笔记取版本 → 一句原因（note_sync_id 门禁）。
    #[test]
    fn 未同步笔记_版本门禁() {
        let vault = temp_vault("gate");
        let cfg = test_cfg("http://127.0.0.1:1", &vault);
        let err = note_sync_id(&cfg, "n.md").unwrap_err();
        assert!(err.to_string().contains("尚未同步"));
        let _ = std::fs::remove_dir_all(&vault);
    }
}
