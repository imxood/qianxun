//! 远程同步客户端（R4）：vault 笔记 + dsh-home（AGENTS.md / skills/**）↔
//! 服务端 `/api/sync/*`（.local/plan/README.md 定稿契约）。
//!
//! 通道与鉴权：PC 以实例凭据走 HTTP——`Authorization: Bearer <instance_token>`，
//! 地址复用 settings.server.url（ws→http / wss→https，语义与在线隧道同源）。
//!
//! 契约（对齐 qx-server web.rs/db.rs 实测实现；字段解析保持容错）：
//! - `GET  /api/sync/changes?cursor=<n>` →
//!   `{changes:[{cursor,kind,id|namespace+key,rev,deleted,updatedAt,title?,tags?,
//!     mtimeMs?,size,contentHash,content}],cursor}`
//!   （kind = `note` | `kv`；note 行带 `id`、kv 行带 `namespace`+`key`；
//!   note 用 content 存正文，kv 的 content 是 JSON 字符串文本——服务端把
//!   value 按任意 JSON 序列化存储，客户端解码一层 JSON 引号）
//! - `PUT  /api/notes/{id}`   `{baseRev,title,tags,body}` →
//!   `200 {rev}` | `409 {error:"conflict",current:{rev,updatedAt,contentHash}}`
//! - `PUT  /api/kv/{ns}/{key}` `{baseRev,value}` → 同上（ns = `dsh-home` | `skills`；
//!   value 传 JSON 字符串，服务端序列化存储，与 changes 回读对称）
//!
//! 409 语义：服务端冲突响应**不含内容**——基准 rev 推进到服务端当前值，
//! 本地文件不动（提交内容就是本地文件本身）；下一轮 pull 拉到远端内容时
//! 按「本地 dirty」安全网走（远端落 remote-conflict 副本、本地保留），
//! 随后以新 baseRev 覆盖服务端收敛。
//!
//! 白名单拒默认（定稿）：笔记库全部 `*.md`（排除隐藏文件与 `.trash`）+
//! dsh-home 仅 `AGENTS.md` 与 `skills/**`（再排除隐藏文件、node_modules/
//! target/dist 等），其余一律不上传；单文件 ≤256KB 内联，超限或二进制跳过。
//!
//! 引擎形态：30s 周期全量扫描（内容 sha256 指纹判变更）——lost-event 安全、
//! 天然 debounce、零新增依赖；inotify 精细 watcher 留待后续。
//!
//! 冲突安全网（拉取侧，绝不丢数据）：拉取遇本地未同步修改（内容指纹与
//! 上次同步不符）时，远端内容写 `<stem>.remote-conflict-<ts>.md` 副本，
//! 本地文件保留，下一轮推送以新 baseRev 覆盖服务端（后写者赢，两端
//! 内容都留有副本）。远端 deleted 的本地安全网：文件先备份进 vault
//! `.trash/` 再删除。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// 单文件内联上限（与服务端 SYNC_INLINE_MAX 同值：≤ 此值正文随 changes 行
/// 内联；超过走 blob 通道）。
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// blob 通道单文件上限（服务端请求体上限 16MiB 内）。
const MAX_BLOB_BYTES: u64 = 16 * 1024 * 1024;
/// 扫描周期（天然 debounce；inotify 精细 watcher 留待后续）。
const SCAN_INTERVAL: Duration = Duration::from_secs(30);
/// 单请求超时。
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
/// 远端删除的本地备份目录（vault 内，notes 清单自动跳过 `.` 开头目录）。
const TRASH_DIR: &str = ".trash";
/// 同步游标与指纹的持久化文件（vault 内隐藏文件，不进白名单）。
const STATE_FILE: &str = ".qianxun-sync.json";
/// 递归扫描深度上限。
const MAX_DEPTH: usize = 8;

// ---------------------------------------------------------------------------
// 配置与状态
// ---------------------------------------------------------------------------

/// 一次同步的输入（纯数据，不依赖 tauri——测试直接构造）。
#[derive(Debug, Clone)]
pub struct SyncConfig {
    /// `http(s)://host[:port]`（由 settings.server.url 翻译）。
    api_base: String,
    instance_token: String,
    vault: PathBuf,
    dsh_home: PathBuf,
}

impl SyncConfig {
    /// 从设置派生；server 三元组或笔记库不齐 → None（引擎置 off）。
    pub fn from_settings(settings: &crate::settings::Settings, dsh_home: PathBuf) -> Option<Self> {
        let server = &settings.server;
        let url = server.url.trim();
        if !url.starts_with("ws://") && !url.starts_with("wss://") {
            return None;
        }
        let authority = url.split("://").nth(1).unwrap_or_default();
        if authority.split('/').next().unwrap_or_default().is_empty() {
            return None;
        }
        if server.instance_id.trim().is_empty() || server.instance_token.trim().is_empty() {
            return None;
        }
        let vault_dir = settings.notes.vault_dir.trim();
        if vault_dir.is_empty() {
            return None;
        }
        let vault = PathBuf::from(vault_dir);
        if !vault.is_dir() {
            return None;
        }
        let api_base = if let Some(rest) = url.strip_prefix("wss://") {
            format!("https://{rest}")
        } else {
            url.replacen("ws://", "http://", 1)
        };
        Some(Self {
            api_base: api_base.trim_end_matches('/').to_owned(),
            instance_token: server.instance_token.clone(),
            vault,
            dsh_home,
        })
    }
}

/// 本地持久化的同步状态（vault/.qianxun-sync.json）。
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
struct SyncState {
    /// 服务端 change_log 游标（增量拉取起点）。
    cursor: u64,
    /// 已知服务端 rev（按同步 id）——PUT 的 baseRev。
    revs: BTreeMap<String, u64>,
    /// 上次同步确认的内容指纹 sha256（按同步 id）——dirty 判定基准。
    fingerprints: BTreeMap<String, String>,
}

/// 一次同步的结果摘要（IPC 可见）。
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    /// 应用的远端变更数（写入或删除）。
    pub pulled: u32,
    /// 推送成功的文件数。
    pub pushed: u32,
    /// 推送 409 次数（服务端冲突响应不含内容：基准 rev 推进、本地不动，
    /// 经下一轮「拉取 dirty 安全网 + 新 baseRev 覆盖」收敛）。
    pub conflicts: u32,
    /// 拉取撞上本地未同步修改的次数（远端内容落 `remote-conflict-` 副本，
    /// 本地保留，下一轮推送覆盖服务端）。
    pub local_conflicts: u32,
    /// 跳过数（超限/二进制/读取失败/非法路径）。
    pub skipped: u32,
    /// 本地已删但远端仍在的条数（首版不推删，仅计数暴露）。
    pub deleted_local: u32,
}

/// 引擎状态（IPC sync_remote_status 返回）。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSyncStatus {
    /// off（未配置）/ idle（上次成功）/ syncing（进行中）/ error（上次失败）。
    pub state: String,
    pub last_pull_at: Option<i64>,
    pub last_push_at: Option<i64>,
    pub last_error: Option<String>,
    pub cursor: u64,
    pub last_report: Option<SyncReport>,
}

impl RemoteSyncStatus {
    fn off() -> Self {
        Self {
            state: "off".into(),
            last_pull_at: None,
            last_push_at: None,
            last_error: None,
            cursor: 0,
            last_report: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 引擎全局（单实例：同一时刻至多一个同步在跑）
// ---------------------------------------------------------------------------

static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Engine {
    status: Option<RemoteSyncStatus>,
}

fn engine() -> &'static Mutex<Engine> {
    ENGINE.get_or_init(|| Mutex::new(Engine::default()))
}

/// 当前引擎状态（未配置/从未跑过 = off）。
pub fn status() -> RemoteSyncStatus {
    engine()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .status
        .clone()
        .unwrap_or_else(RemoteSyncStatus::off)
}

fn set_status(update: impl FnOnce(&mut RemoteSyncStatus)) {
    let mut guard = engine()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let status = guard.status.get_or_insert_with(RemoteSyncStatus::off);
    update(status);
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// 服务循环与 IPC
// ---------------------------------------------------------------------------

/// 常驻服务：周期扫描（配置不齐自动置 off）。由 lib.rs setup spawn。
pub async fn service(app: tauri::AppHandle) {
    loop {
        tick(&app).await;
        tokio::time::sleep(SCAN_INTERVAL).await;
    }
}

/// 一个扫描节拍：读设置 → 配置齐则跑一轮同步 → 状态落引擎。
async fn tick(app: &tauri::AppHandle) {
    let settings = match crate::settings_snapshot(app) {
        Ok(settings) => settings,
        Err(cause) => {
            set_status(|s| {
                s.state = "error".into();
                s.last_error = Some(format!("设置读取失败：{cause}"));
            });
            return;
        }
    };
    let dsh_home = crate::harness::dsh_home(app, &settings);
    let Some(cfg) = SyncConfig::from_settings(&settings, dsh_home) else {
        set_status(|s| {
            if s.state != "off" {
                s.state = "off".into();
            }
        });
        return;
    };
    match run_once(&cfg).await {
        Ok(report) => {
            let cursor = load_state(&cfg).cursor;
            set_status(|s| {
                s.state = "idle".into();
                s.last_error = None;
                s.last_pull_at = Some(now_ms());
                s.last_push_at = Some(now_ms());
                s.cursor = cursor;
                s.last_report = Some(report);
            });
        }
        Err(cause) => set_status(|s| {
            s.state = "error".into();
            s.last_error = Some(cause.to_string());
        }),
    }
}

/// 手动触发一轮同步（IPC）：完成（或失败）后返回最新状态。
#[tauri::command]
pub async fn sync_remote_now(app: tauri::AppHandle) -> Result<RemoteSyncStatus> {
    tick(&app).await;
    Ok(status())
}

/// 查询同步状态（IPC，只读）。
#[tauri::command]
pub fn sync_remote_status() -> RemoteSyncStatus {
    status()
}

// ---------------------------------------------------------------------------
// 同步主流程
// ---------------------------------------------------------------------------

/// 一轮完整同步：先拉（远端变更落地，减少无谓冲突）后推（CAS 上传变更）。
pub async fn run_once(cfg: &SyncConfig) -> Result<SyncReport> {
    if BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(Error::Sync("上一轮同步仍在进行中".into()));
    }
    let result = run_inner(cfg).await;
    BUSY.store(false, Ordering::SeqCst);
    result
}

async fn run_inner(cfg: &SyncConfig) -> Result<SyncReport> {
    let mut state = load_state(cfg);
    let mut report = SyncReport::default();
    let mut errors: Vec<String> = Vec::new();

    // ---- 拉：增量应用远端变更 ----
    if let Err(cause) = pull(cfg, &mut state, &mut report).await {
        errors.push(format!("拉取失败：{cause}"));
    }

    // ---- 推：白名单扫描 + sha256 变更检测 + baseRev CAS ----
    let entries = collect_entries(cfg, &mut report.skipped);
    let live: std::collections::BTreeSet<String> =
        entries.iter().map(|entry| entry.id.clone()).collect();
    // 本地删除检测：上次已同步、现在白名单里没有了（首版不推删，仅计数）。
    report.deleted_local = state
        .fingerprints
        .keys()
        .filter(|id| !live.contains(*id))
        .count() as u32;
    for entry in &entries {
        let Ok(bytes) = std::fs::read(&entry.path) else {
            report.skipped += 1;
            continue;
        };
        // 只同步文本：非 UTF-8（含 NUL 的二进制）一律跳过。
        let Ok(text) = std::str::from_utf8(&bytes) else {
            report.skipped += 1;
            continue;
        };
        if bytes.len() as u64 > MAX_BLOB_BYTES {
            report.skipped += 1;
            continue;
        }
        let content = text.to_owned();
        let fingerprint = sha_hex(content.as_bytes());
        if state
            .fingerprints
            .get(&entry.id)
            .is_some_and(|known| *known == fingerprint)
        {
            continue; // 内容未变
        }
        // 超内联阈值：先直传 blob（服务端按 sha256 校验、幂等），再正常走
        // PUT CAS——服务端把超限正文镜像进 blobs，另一端经 changes 行
        // contentHash→GET blob 取回。
        if bytes.len() as u64 > MAX_FILE_BYTES {
            if let Err(cause) = upload_blob(cfg, &fingerprint, &bytes).await {
                errors.push(format!("blob 上传失败（{}）：{cause}", entry.id));
                report.skipped += 1;
                continue;
            }
        }
        let base_rev = state.revs.get(&entry.id).copied();
        match push_one(cfg, entry, &content, base_rev).await {
            Ok(PushOutcome::Synced { rev }) => {
                state.revs.insert(entry.id.clone(), rev);
                state.fingerprints.insert(entry.id.clone(), fingerprint);
                report.pushed += 1;
            }
            Ok(PushOutcome::Conflict { rev }) => {
                // 服务端 409 只回元数据不含内容：基准 rev 推进到服务端当前，
                // 指纹保持不变——本地文件不动（提交内容就是本地文件本身），
                // 无需副本；下一轮 pull 拉到远端内容时按「本地 dirty」安全网
                // 走（远端落 remote-conflict 副本、本地保留），随后以新
                // baseRev 覆盖服务端收敛。rev=0（响应解析失败）不推进，幂等重试。
                if rev > 0 {
                    state.revs.insert(entry.id.clone(), rev);
                }
                report.conflicts += 1;
            }
            Err(cause) => {
                errors.push(format!("推送失败（{}）：{cause}", entry.id));
                report.skipped += 1;
            }
        }
    }

    if save_state(cfg, &state).is_err() {
        errors.push("同步状态写入失败".into());
    }
    if errors.is_empty() {
        Ok(report)
    } else {
        Err(Error::Sync(errors.join("；")))
    }
}

// ---- 拉 ----

#[derive(Deserialize)]
struct ChangesResponse {
    #[serde(default)]
    changes: Vec<RemoteChange>,
    #[serde(default)]
    cursor: u64,
}

#[derive(Deserialize)]
struct RemoteChange {
    /// `note` | `kv`（服务端字段名 `kind`；`table` 留作兼容别名）。
    #[serde(default, alias = "table")]
    kind: String,
    /// note 行的标识（`id`）；kv 行走 `key`（两字段容错兼收）。
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    key: Option<String>,
    /// kv 行的 namespace（服务端 kv 行专用；白名单外不应用）。
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    deleted: bool,
    /// note/kv 统一内容字段（服务端两表都用 `content`；null = 墓碑/超限走 blob）。
    #[serde(default)]
    content: Option<String>,
    /// 旧版兼容别名（kv 曾计划用 value）。
    #[serde(default)]
    value: Option<String>,
    /// 内容指纹：content = null 且非墓碑时经 blob 端点取回（校验此哈希）。
    #[serde(default, rename = "contentHash")]
    content_hash: Option<String>,
    #[serde(default)]
    rev: u64,
}

impl RemoteChange {
    fn content(&self) -> Option<&str> {
        self.content.as_deref().or(self.value.as_deref())
    }

    /// note 行取 `id`，kv 行取 `key`（服务端 note 行只有 id、kv 行只有 key）。
    fn id(&self) -> &str {
        self.id
            .as_deref()
            .or(self.key.as_deref())
            .unwrap_or_default()
    }

    /// 去重键：kv 行必须带 namespace（裸 key 跨 namespace 会撞——
    /// `settings/AGENTS.md` 与 `dsh-home/AGENTS.md` 是两把不同的钥匙）。
    fn dedup_key(&self) -> String {
        match self.namespace.as_deref() {
            Some(ns) if !ns.is_empty() => {
                format!("{ns}\u{1}{}", self.key.as_deref().unwrap_or_default())
            }
            _ => self.id().to_owned(),
        }
    }
}

async fn pull(cfg: &SyncConfig, state: &mut SyncState, report: &mut SyncReport) -> Result<()> {
    let url = format!("{}/api/sync/changes?cursor={}", cfg.api_base, state.cursor);
    let resp = client()
        .get(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    if !resp.status().is_success() {
        return Err(Error::Sync(format!("HTTP {}", resp.status())));
    }
    let body: ChangesResponse = resp
        .json()
        .await
        .map_err(|cause| Error::Sync(format!("响应解析失败：{cause}")))?;
    // 同一 id 可能拉到多条历史变更（含本端自己刚推、下轮回拉的条目），
    // 只有最高 rev 是当前事实——按 id 去重取最新，避免中间态误判冲突。
    // （服务端按 cursor 升序返回；同键行 rev 与 cursor 同序，rev 最高即末行，
    // 其 deleted 就是键级现状——change_log 行级 deleted 是历史标志，不可逐行扫。）
    let mut latest: BTreeMap<String, RemoteChange> = BTreeMap::new();
    for change in body.changes {
        let id = change.dedup_key();
        match latest.get(&id) {
            Some(existing) if existing.rev >= change.rev => {}
            _ => {
                latest.insert(id, change);
            }
        }
    }
    for (_, change) in latest {
        let kind = match change.kind.as_str() {
            "note" => SyncKind::Note,
            "kv" => SyncKind::Kv,
            _ => {
                report.skipped += 1;
                continue;
            }
        };
        // kv namespace 白名单：客户端只认领 dsh-home/skills 两个命名空间，
        // 其它 ns 的变更没有本地落点——跳过（不能按裸 key 串写到本地）。
        if kind == SyncKind::Kv {
            let ns = change.namespace.as_deref().unwrap_or_default();
            if ns != "dsh-home" && ns != "skills" {
                report.skipped += 1;
                continue;
            }
        }
        let id = change.id().to_owned();
        if id.is_empty() || !valid_rel_id(&id) {
            report.skipped += 1;
            continue;
        }
        if change.deleted {
            match apply_remote_deletion(cfg, &id, kind) {
                Ok(applied) => {
                    if applied {
                        report.pulled += 1;
                    }
                    state.fingerprints.remove(&id);
                    state.revs.remove(&id);
                }
                Err(_) => report.skipped += 1,
            }
            continue;
        }
        let raw = match change.content().map(str::to_owned) {
            Some(raw) => raw,
            // content = null 且非墓碑：正文超限走 blob——按 contentHash 取回
            // 并校验哈希；取失败（网络/404/哈希不符）整轮报错、cursor 不推进，
            // 下轮重拉（服务端保证 blob 先于 change 行可见，404 仅异常态）。
            None => match change.content_hash.as_deref() {
                Some(sha) if sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) => {
                    fetch_blob(cfg, sha).await?
                }
                _ => {
                    report.skipped += 1;
                    continue;
                }
            },
        };
        // kv 的 content 是服务端 serde_json 序列化后的存储文本（JSON 字符串
        // 带引号）；解码一层拿回原文，非 JSON 字符串（对端发裸文本）原样容错。
        let text = if kind == SyncKind::Kv {
            serde_json::from_str::<String>(&raw).unwrap_or(raw)
        } else {
            raw
        };
        let known_fp = state.fingerprints.get(&id).cloned();
        match apply_remote_content(cfg, &id, kind, &text, known_fp.as_deref()) {
            Ok(ApplyOutcome::Unchanged) => {}
            Ok(ApplyOutcome::Applied) => {
                report.pulled += 1;
                state.revs.insert(id.clone(), change.rev);
                state
                    .fingerprints
                    .insert(id.clone(), sha_hex(text.as_bytes()));
            }
            Ok(ApplyOutcome::ConflictLocal) => {
                // 本地有未同步修改：远端内容已落 remote-conflict 副本，
                // 本地保留；基准 rev 推进，下一轮推送覆盖服务端。
                report.local_conflicts += 1;
                state.revs.insert(id.clone(), change.rev);
            }
            Err(_) => report.skipped += 1,
        }
    }
    if body.cursor > state.cursor {
        state.cursor = body.cursor;
    }
    Ok(())
}

// ---- 推 ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncKind {
    Note,
    Kv,
}

struct Entry {
    id: String,
    path: PathBuf,
    kind: SyncKind,
    /// kv 的 namespace（dsh-home | skills）；note 为 None。
    ns: Option<&'static str>,
}

enum PushOutcome {
    Synced {
        rev: u64,
    },
    /// 409：服务端只回元数据（current.rev 等），不含内容。
    Conflict {
        rev: u64,
    },
}

async fn push_one(
    cfg: &SyncConfig,
    entry: &Entry,
    content: &str,
    base_rev: Option<u64>,
) -> Result<PushOutcome> {
    let (url, payload) = match entry.kind {
        // note：服务端 NotePutBody = {baseRev,title,tags,body}——正文在 body；
        // title/tags 是列表展示元数据，取文件名 stem、空 tags。
        SyncKind::Note => {
            let title = entry
                .id
                .rsplit('/')
                .next()
                .unwrap_or(&entry.id)
                .trim_end_matches(".md")
                .to_owned();
            (
                format!("{}/api/notes/{}", cfg.api_base, encode_segments(&entry.id)),
                serde_json::json!({
                    "baseRev": base_rev,
                    "title": title,
                    "tags": [],
                    "body": content,
                }),
            )
        }
        // kv：服务端把 value 当任意 JSON 序列化存储——传 JSON 字符串，
        // changes 回读 content 即同形文本（客户端拉取侧解码一层引号）。
        SyncKind::Kv => {
            let ns = entry.ns.expect("kv 必带 ns");
            (
                format!(
                    "{}/api/kv/{}/{}",
                    cfg.api_base,
                    ns,
                    encode_segments(&entry.id)
                ),
                serde_json::json!({ "baseRev": base_rev, "value": content }),
            )
        }
    };
    let resp = client()
        .put(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    let code = resp.status();
    if code.as_u16() == 409 {
        #[derive(Deserialize)]
        struct ConflictBody {
            #[serde(default)]
            current: Option<ConflictCurrent>,
        }
        #[derive(Deserialize)]
        struct ConflictCurrent {
            #[serde(default)]
            rev: u64,
        }
        // 409 body = {error:"conflict", current:{rev,updatedAt,contentHash}}；
        // contentHash 是指纹不是内容——解析失败 rev 记 0（不推进基准，幂等重试）。
        let body: ConflictBody = resp.json().await.unwrap_or(ConflictBody { current: None });
        let rev = body.current.as_ref().map(|c| c.rev).unwrap_or_default();
        return Ok(PushOutcome::Conflict { rev });
    }
    if !code.is_success() {
        return Err(Error::Sync(format!("HTTP {code}")));
    }
    #[derive(Deserialize)]
    struct OkBody {
        #[serde(default)]
        rev: u64,
    }
    let body: OkBody = resp
        .json()
        .await
        .map_err(|cause| Error::Sync(format!("响应解析失败：{cause}")))?;
    Ok(PushOutcome::Synced { rev: body.rev })
}

// ---------------------------------------------------------------------------
// 本地应用（拉取侧）
// ---------------------------------------------------------------------------

enum ApplyOutcome {
    /// 本地与远端一致 / 目标不存在无需动作。
    Unchanged,
    /// 已写入或已删除。
    Applied,
    /// 本地有未同步修改：远端内容落 remote-conflict 副本，本地保留。
    ConflictLocal,
}

/// 应用远端内容：clean（内容与上次同步指纹一致）才直接覆盖；
/// 本地 dirty 时远端内容写 `<stem>.remote-conflict-<ts>.md` 副本、本地保留。
fn apply_remote_content(
    cfg: &SyncConfig,
    id: &str,
    kind: SyncKind,
    text: &str,
    known_fp: Option<&str>,
) -> Result<ApplyOutcome> {
    let path = resolve_local(cfg, id, kind)?;
    let local = std::fs::read_to_string(&path).ok();
    if local.as_deref() == Some(text) {
        return Ok(ApplyOutcome::Unchanged);
    }
    let local_dirty = match (&local, known_fp) {
        (Some(local_text), Some(fp)) => sha_hex(local_text.as_bytes()) != fp,
        // 本地有文件但从未同步过：保守视为 dirty（远端内容落副本）。
        (Some(_), None) => true,
        _ => false,
    };
    if local_dirty {
        let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
        let stem = file_stem(&path);
        let backup = path.with_file_name(format!("{stem}.remote-conflict-{stamp}.md"));
        crate::atomic::write(&backup, text.as_bytes())
            .map_err(|cause| Error::Sync(format!("远端冲突副本写入失败：{cause}")))?;
        return Ok(ApplyOutcome::ConflictLocal);
    }
    ensure_parent(&path)?;
    crate::atomic::write(&path, text.as_bytes())
        .map_err(|cause| Error::Sync(format!("写入失败：{cause}")))?;
    Ok(ApplyOutcome::Applied)
}

/// 应用远端删除：clean 文件先备份进 vault `.trash/` 再删；
/// 本地 dirty（有未同步修改）时保留本地（本地赢，不删）。
fn apply_remote_deletion(cfg: &SyncConfig, id: &str, kind: SyncKind) -> Result<bool> {
    let path = resolve_local(cfg, id, kind)?;
    if !path.exists() {
        return Ok(false);
    }
    let trash = cfg.vault.join(TRASH_DIR);
    std::fs::create_dir_all(&trash)
        .map_err(|cause| Error::Sync(format!("建回收目录失败：{cause}")))?;
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(trash.join(format!("remote-{stamp}-{name}")), text)
        .map_err(|cause| Error::Sync(format!("删除备份失败：{cause}")))?;
    let _ = std::fs::remove_file(&path);
    Ok(true)
}

// ---------------------------------------------------------------------------
// 白名单扫描
// ---------------------------------------------------------------------------

/// 白名单条目集合：vault *.md + dsh-home AGENTS.md + skills/**。
/// 超限文件在扫描时即排除并计 skipped；二进制在 push 阶段再校验。
fn collect_entries(cfg: &SyncConfig, skipped: &mut u32) -> Vec<Entry> {
    let mut out = Vec::new();
    // 笔记库：全部 .md（collect 侧排除隐藏目录与 .trash）。
    walk(&cfg.vault, 0, &mut |path| {
        let name = entry_name(path);
        if path.is_dir() {
            return name.starts_with('.');
        }
        if name.starts_with('.') || !name.to_lowercase().ends_with(".md") {
            return false;
        }
        // 冲突安全网副本（-conflict-<时间戳>.md）只留本地，不再同步
        // （它们是快照不是活文档；推出去还会在另一端生成新副本）。
        if name.contains("-conflict-") {
            return false;
        }
        if let Ok(rel) = path.strip_prefix(&cfg.vault) {
            out.push(Entry {
                id: rel.to_string_lossy().replace('\\', "/"),
                path: path.to_path_buf(),
                kind: SyncKind::Note,
                ns: None,
            });
        }
        false
    });
    // dsh-home：AGENTS.md（存在才收）。
    let agents = cfg.dsh_home.join("AGENTS.md");
    if agents.is_file() {
        out.push(Entry {
            id: "AGENTS.md".into(),
            path: agents,
            kind: SyncKind::Kv,
            ns: Some("dsh-home"),
        });
    }
    // dsh-home：skills/**（排除隐藏/node_modules/target/dist 与超限）。
    let skills = cfg.dsh_home.join("skills");
    if skills.is_dir() {
        walk(&skills, 0, &mut |path| {
            let name = entry_name(path);
            if path.is_dir() {
                return name.starts_with('.')
                    || matches!(name.as_str(), "node_modules" | "target" | "dist" | "build");
            }
            if name.starts_with('.') {
                return false;
            }
            if std::fs::metadata(path)
                .map(|meta| meta.len())
                .unwrap_or(u64::MAX)
                > MAX_FILE_BYTES
            {
                *skipped += 1;
                return false;
            }
            if let Ok(rel) = path.strip_prefix(&cfg.dsh_home) {
                out.push(Entry {
                    id: rel.to_string_lossy().replace('\\', "/"),
                    path: path.to_path_buf(),
                    kind: SyncKind::Kv,
                    ns: Some("skills"),
                });
            }
            false
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 浅层遍历辅助：对每个 entry 调 visit；visit(目录) 返回 true = 跳过该目录。
fn walk(dir: &Path, depth: usize, visit: &mut dyn FnMut(&Path) -> bool) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if visit(&path) {
            continue;
        }
        if path.is_dir() {
            walk(&path, depth + 1, visit);
        }
    }
}

// ---------------------------------------------------------------------------
// 工具
// ---------------------------------------------------------------------------

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

// ---- blob 通道（>256KiB 正文，`/api/sync/blobs/{sha256}`）----

/// 直传 blob：sha256 必须与内容一致（服务端校验），同哈希幂等。
async fn upload_blob(cfg: &SyncConfig, sha: &str, bytes: &[u8]) -> Result<()> {
    let url = format!("{}/api/sync/blobs/{sha}", cfg.api_base);
    let resp = client()
        .put(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .body(bytes.to_vec())
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    if !resp.status().is_success() {
        return Err(Error::Sync(format!("HTTP {}", resp.status())));
    }
    Ok(())
}

/// 取回 blob 并校验内容哈希（远端数据不可信）。
async fn fetch_blob(cfg: &SyncConfig, sha: &str) -> Result<String> {
    let url = format!("{}/api/sync/blobs/{sha}", cfg.api_base);
    let resp = client()
        .get(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    if !resp.status().is_success() {
        return Err(Error::Sync(format!(
            "blob 拉取失败：HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|cause| Error::Sync(format!("blob 读取失败：{cause}")))?;
    let digest = sha_hex(&bytes);
    if digest != sha {
        return Err(Error::Sync(format!(
            "blob 哈希不符：期望 {sha} 实得 {digest}"
        )));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn sha_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn entry_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into())
}

fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|cause| Error::Sync(format!("建目录失败：{cause}")))?;
    }
    Ok(())
}

/// 同步 id 合法性：拒绝绝对路径、`..` 与反斜杠（远端数据不可信）。
fn valid_rel_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('/')
        && !id.contains('\\')
        && !id.split('/').any(|part| part == "..")
}

/// id → 本地绝对路径（note→vault、kv→dsh-home；配合 valid_rel_id 双保险）。
fn resolve_local(cfg: &SyncConfig, id: &str, kind: SyncKind) -> Result<PathBuf> {
    if !valid_rel_id(id) {
        return Err(Error::Sync(format!("非法同步路径：{id}")));
    }
    let root = match kind {
        SyncKind::Note => &cfg.vault,
        SyncKind::Kv => &cfg.dsh_home,
    };
    Ok(root.join(id))
}

/// 路径段百分号编码（URL path 未保留字符直通）。
fn encode_segments(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for byte in id.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn state_path(cfg: &SyncConfig) -> PathBuf {
    cfg.vault.join(STATE_FILE)
}

fn load_state(cfg: &SyncConfig) -> SyncState {
    std::fs::read_to_string(state_path(cfg))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_state(cfg: &SyncConfig, state: &SyncState) -> Result<()> {
    let text = serde_json::to_string(state).map_err(|cause| Error::Sync(format!("{cause}")))?;
    crate::atomic::write(&state_path(cfg), text.as_bytes())
        .map_err(|cause| Error::Sync(format!("状态写入失败：{cause}")))
}

// ---------------------------------------------------------------------------
// 测试：内存 axum mock 全链 + 白名单规则
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::{Path as AxPath, Query, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, put};
    use axum::{Json, Router};
    use std::collections::HashMap;
    use std::sync::Arc;

    /// mock 服务端（忠实模拟 qx-server db.rs/web.rs 真实行为）：
    /// 内存 notes/kv 两表 + change_log + blobs；句柄留给测试注入「另一端」的
    /// 修改与删除。
    /// - notes 表：id → (body 原文, rev)
    /// - kv 表：拼接键 → (value 的 JSON 序列化文本[带引号], rev)——服务端把
    ///   KvPutBody.value 当任意 JSON serde_json::to_vec 存储
    /// - blobs 表：sha256hex → 原始字节（PUT 校验哈希、幂等；note/kv 超限
    ///   正文由 put 侧镜像，模拟服务端 note_put/kv_put 的 blobs 镜像行为）
    /// - log 行：change_json 形状所需的 (kind, id, namespace, key, rev)
    struct Mock {
        notes: Mutex<BTreeMap<String, (String, u64)>>,
        kv: Mutex<BTreeMap<String, (String, u64)>>,
        blobs: Mutex<BTreeMap<String, Vec<u8>>>,
        log: Mutex<Vec<LogEntry>>,
        next_rev: std::sync::atomic::AtomicU64,
    }

    /// mock 侧镜像：超限正文写入 blobs（模拟服务端 note_put/kv_put 行为）。
    fn mirror_blob(mock: &Mock, content: &str) {
        if content.len() as u64 > MAX_FILE_BYTES {
            mock.blobs
                .lock()
                .unwrap()
                .insert(sha_hex(content.as_bytes()), content.as_bytes().to_vec());
        }
    }

    #[derive(Clone)]
    struct LogEntry {
        kind: &'static str,
        /// 表键（note = id；kv = 拼接键）。
        id: String,
        /// kv 行的 namespace（note 行为空串）。
        ns: String,
        /// kv 行的 key（URL 段，note 行复用 id）。
        key: String,
        rev: u64,
    }

    type Shared = Arc<Mock>;

    async fn changes(
        State(mock): State<Shared>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Json<serde_json::Value> {
        let since: u64 = query
            .get("cursor")
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(0);
        let log = mock.log.lock().unwrap().clone();
        let mut items = Vec::new();
        let mut max_rev = 0u64;
        for entry in log {
            if entry.rev <= since {
                continue;
            }
            max_rev = max_rev.max(entry.rev);
            let stored = match entry.kind {
                "note" => mock.notes.lock().unwrap().get(&entry.id).cloned(),
                _ => mock.kv.lock().unwrap().get(&entry.id).cloned(),
            };
            // 行形状对齐服务端 change_json：note 行带 id、kv 行带 namespace+key；
            // content 统一字段（null = 删除墓碑或超限走 blob），超限行带 contentHash。
            let mut item = if entry.kind == "note" {
                serde_json::json!({ "kind": "note", "id": entry.id })
            } else {
                serde_json::json!({
                    "kind": "kv", "namespace": entry.ns, "key": entry.key
                })
            };
            item["deleted"] = serde_json::Value::Bool(stored.is_none());
            item["rev"] = serde_json::json!(entry.rev);
            match stored {
                Some((content, _)) => {
                    let bytes = content.as_bytes();
                    item["contentHash"] = serde_json::json!(sha_hex(bytes));
                    // 模拟服务端内联分界：≤ SYNC_INLINE_MAX 内联，超限 content=null。
                    item["content"] = if bytes.len() as u64 > MAX_FILE_BYTES {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(content)
                    };
                }
                // 表里没有 = 删除墓碑（content null，无内容哈希需求）。
                None => item["content"] = serde_json::Value::Null,
            }
            items.push(item);
        }
        Json(serde_json::json!({ "changes": items, "cursor": max_rev }))
    }

    async fn put_note(
        State(mock): State<Shared>,
        AxPath(id): AxPath<String>,
        Json(payload): Json<serde_json::Value>,
    ) -> Response {
        // NotePutBody{baseRev,title,tags,body}——正文在 body；超限镜像 blobs
        //（模拟服务端 note_put）。
        let body = payload["body"].as_str().unwrap_or_default().to_owned();
        mirror_blob(&mock, &body);
        let deleted = payload["deleted"].as_bool().unwrap_or(false);
        put_entry(
            &mock,
            &mock.notes,
            "note",
            &id,
            &id,
            "",
            &body,
            deleted,
            payload["baseRev"].as_u64(),
        )
        .await
    }

    async fn put_kv(
        State(mock): State<Shared>,
        AxPath((ns, key)): AxPath<(String, String)>,
        Json(payload): Json<serde_json::Value>,
    ) -> Response {
        // KvPutBody{baseRev,value:任意 JSON}——serde_json::to_vec 存储（字符串带引号）。
        let stored = match payload.get("value") {
            Some(json) => serde_json::to_vec(json)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default(),
            None => String::new(),
        };
        let deleted = payload["deleted"].as_bool().unwrap_or(false);
        let id = format!("{ns}/{key}");
        mirror_blob(&mock, &stored);
        put_entry(
            &mock,
            &mock.kv,
            "kv",
            &id,
            &key,
            &ns,
            &stored,
            deleted,
            payload["baseRev"].as_u64(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_entry(
        mock: &Mock,
        table: &Mutex<BTreeMap<String, (String, u64)>>,
        kind: &'static str,
        id: &str,
        key: &str,
        ns: &str,
        content: &str,
        deleted: bool,
        base: Option<u64>,
    ) -> Response {
        let mut guard = table.lock().unwrap();
        match guard.get(id) {
            // CAS：baseRev 与现 rev 不符（含现存在但 base=None）→ 409。
            // 409 body 忠实服务端：{error:"conflict",current:{rev,...}}，无内容。
            Some((_, current_rev)) if base != Some(*current_rev) => {
                let current_rev = *current_rev;
                drop(guard);
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "conflict",
                        "current": { "rev": current_rev }
                    })),
                )
                    .into_response();
            }
            _ => {}
        }
        let rev = mock
            .next_rev
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if deleted {
            guard.remove(id);
        } else {
            guard.insert(id.to_owned(), (content.to_owned(), rev));
        }
        drop(guard);
        mock.log.lock().unwrap().push(LogEntry {
            kind,
            id: id.to_owned(),
            ns: ns.to_owned(),
            key: key.to_owned(),
            rev,
        });
        (StatusCode::OK, Json(serde_json::json!({ "rev": rev }))).into_response()
    }

    /// blob 拉取：octet-stream，无此 blob 404（对齐服务端 sync_blob_get）。
    async fn blob_get(State(mock): State<Shared>, AxPath(sha): AxPath<String>) -> Response {
        match mock.blobs.lock().unwrap().get(&sha).cloned() {
            Some(bytes) => (
                [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
                bytes,
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    /// blob 上传：校验 sha256 与内容一致、同哈希幂等（对齐服务端 sync_blob_put）。
    async fn blob_put(
        State(mock): State<Shared>,
        AxPath(sha): AxPath<String>,
        body: Bytes,
    ) -> Response {
        if sha_hex(&body) != sha {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "hash mismatch" })),
            )
                .into_response();
        }
        mock.blobs
            .lock()
            .unwrap()
            .entry(sha)
            .or_insert_with(|| body.to_vec());
        (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
    }

    async fn spawn_mock() -> (String, Shared) {
        let mock: Shared = Arc::new(Mock {
            notes: Mutex::new(BTreeMap::new()),
            kv: Mutex::new(BTreeMap::new()),
            blobs: Mutex::new(BTreeMap::new()),
            log: Mutex::new(Vec::new()),
            next_rev: std::sync::atomic::AtomicU64::new(1),
        });
        let app = Router::new()
            .route("/api/sync/changes", get(changes))
            .route(
                "/api/notes/{*id}",
                put(put_note).layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .route(
                "/api/kv/{ns}/{*key}",
                put(put_kv).layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .route(
                "/api/sync/blobs/{sha}",
                get(blob_get)
                    .put(blob_put)
                    .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .with_state(Arc::clone(&mock));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (format!("http://{addr}"), mock)
    }

    fn test_cfg(api_base: &str, vault: &Path, dsh_home: &Path) -> SyncConfig {
        SyncConfig {
            api_base: api_base.to_owned(),
            instance_token: "itok".into(),
            vault: vault.to_path_buf(),
            dsh_home: dsh_home.to_path_buf(),
        }
    }

    /// 测试注入「另一端」的 note 变更 log 行（change_json 的 note 行形状）。
    fn push_note_log(mock: &Mock, id: &str, rev: u64) {
        mock.log.lock().unwrap().push(LogEntry {
            kind: "note",
            id: id.to_owned(),
            ns: String::new(),
            key: id.to_owned(),
            rev,
        });
    }

    /// 测试注入「另一端」的 kv 变更 log 行（表键 = `{ns}/{key}` 拼接）。
    fn push_kv_log(mock: &Mock, ns: &str, key: &str, rev: u64, content: &str) {
        mock.kv
            .lock()
            .unwrap()
            .insert(format!("{ns}/{key}"), (content.to_owned(), rev));
        mock.log.lock().unwrap().push(LogEntry {
            kind: "kv",
            id: format!("{ns}/{key}"),
            ns: ns.to_owned(),
            key: key.to_owned(),
            rev,
        });
    }

    fn temp_roots(tag: &str) -> (PathBuf, PathBuf) {
        let vault = std::env::temp_dir().join(format!("qx-rsync-{tag}-vault"));
        let dsh = std::env::temp_dir().join(format!("qx-rsync-{tag}-dsh"));
        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(&dsh).unwrap();
        (vault, dsh)
    }

    /// 跨 namespace 同名 key 隔离：settings/AGENTS.md（白名单外，rev 更高）
    /// 不得吃掉 dsh-home/AGENTS.md 的去重位、更不得串写本地——
    /// kv 去重键必须带 namespace；白名单外 ns 的行计 skipped。
    #[tokio::test]
    async fn 跨namespace同名键隔离() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("kv-ns");
        // 故意让白名单外 ns 的行 rev 更高：若去重键丢 namespace，
        // 它会覆盖 dsh-home 行的去重位并把内容串写到本地 AGENTS.md。
        push_kv_log(&mock, "dsh-home", "AGENTS.md", 1, "dsh-home的值");
        push_kv_log(&mock, "settings", "AGENTS.md", 2, "别的ns的值");

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("首轮同步");

        let local = std::fs::read_to_string(dsh.join("AGENTS.md")).unwrap();
        assert_eq!(local, "dsh-home的值", "白名单外 ns 不得串写本地");
        assert_eq!(report.skipped, 1, "settings 行应计 skipped");
        assert_eq!(report.pulled, 1, "dsh-home 行应正常应用");

        // 稳定轮：cursor 已推进，零动作。
        let report2 = run_inner(&cfg).await.expect("稳定轮");
        assert_eq!(report2.pushed, 0);
        assert_eq!(report2.pulled, 0);
        assert_eq!(report2.skipped, 0);

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// 大文件（>256KiB 内联阈值）走 blob 通道往返：A 端直传 blob + PUT，
    /// B 端 changes 行 content=null+contentHash → GET blob 落地。
    #[tokio::test]
    async fn 大文件经blob往返同步() {
        let (base, mock) = spawn_mock().await;
        let (vault_a, dsh_a) = temp_roots("blob-a");
        let (vault_b, dsh_b) = temp_roots("blob-b");
        // ~1.2MB 合法 UTF-8 文本（> MAX_FILE_BYTES=256KiB，< blob 上限）。
        let big = "长文内容".repeat(100_000);
        std::fs::write(vault_a.join("big.md"), &big).unwrap();

        let cfg_a = test_cfg(&base, &vault_a, &dsh_a);
        let cfg_b = test_cfg(&base, &vault_b, &dsh_b);
        let report_a = run_inner(&cfg_a).await.expect("A 端推送大文件");
        assert_eq!(report_a.pushed, 1, "大文件应推送成功（blob 通道）");

        let sha = sha_hex(big.as_bytes());
        assert!(
            mock.blobs.lock().unwrap().contains_key(&sha),
            "直传 blob 应已在服务端"
        );

        let report_b = run_inner(&cfg_b).await.expect("B 端拉取");
        assert_eq!(report_b.pulled, 1, "B 端应经 blob 取回大文件");
        assert_eq!(
            std::fs::read_to_string(vault_b.join("big.md")).unwrap(),
            big,
            "blob 往返内容应一致"
        );

        // 双端各自稳定轮：零动作（B 端 fingerprint 已建立）。
        let report_a2 = run_inner(&cfg_a).await.expect("A 端稳定轮");
        assert_eq!(report_a2.pushed, 0);
        assert_eq!(report_a2.pulled, 0);
        let report_b2 = run_inner(&cfg_b).await.expect("B 端稳定轮");
        assert_eq!(report_b2.pushed, 0, "B 端不应把刚拉回的内容重推");
        assert_eq!(report_b2.pulled, 0);

        let _ = std::fs::remove_dir_all(&vault_a);
        let _ = std::fs::remove_dir_all(&dsh_a);
        let _ = std::fs::remove_dir_all(&vault_b);
        let _ = std::fs::remove_dir_all(&dsh_b);
    }

    #[tokio::test]
    async fn 首推幂等与远端变更拉取() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("basic");
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        std::fs::write(dsh.join("AGENTS.md"), "rules v1").unwrap();

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("首轮应成功");
        assert_eq!(report.pushed, 2, "一篇笔记 + AGENTS.md");
        let report2 = run_inner(&cfg).await.expect("次轮应成功");
        assert_eq!(report2.pushed, 0, "内容未变不应重推");
        assert_eq!(report2.pulled, 0, "无新变更不应拉到");

        // 「另一端」修改笔记：注入服务端新内容 + log。
        let rev = mock
            .next_rev
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        mock.notes
            .lock()
            .unwrap()
            .insert("a.md".into(), ("服务端新内容".into(), rev));
        push_note_log(&mock, "a.md", rev);

        let report3 = run_inner(&cfg).await.expect("拉取轮应成功");
        assert_eq!(report3.pulled, 1, "应拉到远端变更");
        assert_eq!(
            std::fs::read_to_string(vault.join("a.md")).unwrap(),
            "服务端新内容",
            "远端内容应落地本地"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 拉取遇本地未同步修改写远端副本并保留本地() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("dirty");
        std::fs::write(vault.join("a.md"), "本地未推送的修改").unwrap();

        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首轮推上去");
        // 另一端改同一条。
        let rev = mock
            .next_rev
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        mock.notes
            .lock()
            .unwrap()
            .insert("a.md".into(), ("另一端的改动".into(), rev));
        push_note_log(&mock, "a.md", rev);

        // 本地也改（dirty）。
        std::fs::write(vault.join("a.md"), "本地第二轮修改").unwrap();
        let report = run_inner(&cfg).await.expect("冲突轮应完成");
        assert_eq!(report.local_conflicts, 1, "应识别本地 dirty 冲突");
        assert!(
            std::fs::read_to_string(vault.join("a.md"))
                .unwrap()
                .contains("本地第二轮修改"),
            "本地文件必须保留"
        );
        let entries: Vec<String> = std::fs::read_dir(&vault)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let remote_copy = entries
            .iter()
            .find(|n| n.contains("remote-conflict"))
            .expect("应有远端内容副本");
        assert_eq!(
            std::fs::read_to_string(vault.join(remote_copy)).unwrap(),
            "另一端的改动",
            "副本必须保留远端内容"
        );

        // 同一轮内收敛：冲突（远端落副本、本地保留）后以新 baseRev
        // 覆盖服务端（后写者赢）。
        assert_eq!(report.pushed, 1, "本地修改应推上服务端");
        assert_eq!(
            mock.notes.lock().unwrap().get("a.md").unwrap().0,
            "本地第二轮修改"
        );

        // 再一轮：全量稳定，无新动作。
        let report2 = run_inner(&cfg).await.expect("稳定轮应成功");
        assert_eq!(report2.pushed, 0, "稳定后不应重推");
        assert_eq!(report2.pulled, 0, "稳定后不应再拉到");

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 推送409基准推进经拉取收敛() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("push409");
        std::fs::write(vault.join("a.md"), "版本一").unwrap();
        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首轮成功");
        let server_rev = mock.notes.lock().unwrap().get("a.md").unwrap().1;

        // 手动破坏 CAS 基准（revs 删掉 → baseRev=0 而服务端已存在 → 409），
        // 保持指纹为旧内容以让变更检测放行；cursor 推进让 pull 侧无新变更
        // （模拟「基准记录丢失」的推送窗口冲突：服务端 409 不含内容，
        // 客户端只能推进基准、本地不动，下一轮以新 baseRev 覆盖收敛）。
        let state_path = vault.join(STATE_FILE);
        let mut state: SyncState =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        state.revs.remove("a.md");
        // cursor 同时推到 a.md 的当前 rev：吞掉本端自己产生的 log 条目
        // （真实对应「pull 已推进游标但 revs 基准单独丢失」——下一轮 pull
        // 无新变更，baseRev 缺失直达 409，走「基准推进→新 baseRev 覆盖」收敛）。
        state.cursor = server_rev;
        std::fs::write(&state_path, serde_json::to_string(&state).unwrap()).unwrap();
        std::fs::write(vault.join("a.md"), "版本二").unwrap();

        let report = run_inner(&cfg).await.expect("冲突轮应完成而不报错");
        assert_eq!(report.conflicts, 1, "应发生一次推送冲突");
        let entries: Vec<String> = std::fs::read_dir(&vault)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !entries.iter().any(|n| n.contains("-conflict-")),
            "服务端 409 无内容，不应产生任何冲突副本"
        );
        assert_eq!(
            std::fs::read_to_string(vault.join("a.md")).unwrap(),
            "版本二",
            "本地文件必须不动（提交内容不丢）"
        );
        let state: SyncState =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(
            state.revs.get("a.md"),
            Some(&server_rev),
            "409 后基准应推进到服务端 rev"
        );

        // 下一轮：pull 无新变更（cursor 已在最新），push 以新 baseRev 过 CAS 覆盖。
        let report2 = run_inner(&cfg).await.expect("收敛轮应成功");
        assert_eq!(report2.pushed, 1, "新基准应让本地修改覆盖服务端");
        assert_eq!(
            mock.notes.lock().unwrap().get("a.md").unwrap().0,
            "版本二",
            "服务端应收敛到本地修改"
        );

        // 再一轮：全量稳定，无新动作。
        let report3 = run_inner(&cfg).await.expect("稳定轮应成功");
        assert_eq!(report3.pushed, 0, "稳定后不应重推");
        assert_eq!(report3.conflicts, 0, "稳定后不应再有冲突");

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 远端删除备份进回收目录() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("del");
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首轮推上去");

        // 另一端删除：表移除 + log 注入删除变更。
        mock.notes.lock().unwrap().remove("a.md");
        let rev = mock
            .next_rev
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        push_note_log(&mock, "a.md", rev);

        let report = run_inner(&cfg).await.expect("删除轮应成功");
        assert_eq!(report.pulled, 1, "应应用删除变更");
        assert!(!vault.join("a.md").exists(), "本地文件应删除");
        let trash = vault.join(".trash");
        let backed: Vec<String> = std::fs::read_dir(&trash)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            backed
                .iter()
                .any(|n| n.starts_with("remote-") && n.contains("a.md")),
            "删除前应备份进 .trash，实际 {backed:?}"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[test]
    fn 白名单与排除规则() {
        let (vault, dsh) = temp_roots("wl");
        std::fs::create_dir_all(vault.join(".trash")).unwrap();
        std::fs::create_dir_all(dsh.join("skills").join("ok").join("node_modules")).unwrap();
        std::fs::create_dir_all(dsh.join("skills").join("hidden")).unwrap();
        std::fs::write(vault.join("keep.md"), "x").unwrap();
        std::fs::write(vault.join("keep-conflict-20261114010101.md"), "snapshot").unwrap();
        std::fs::write(vault.join(".hidden.md"), "x").unwrap();
        std::fs::write(vault.join(".trash").join("gone.md"), "x").unwrap();
        std::fs::write(vault.join("notes.txt"), "x").unwrap();
        std::fs::write(vault.join(STATE_FILE), "{}").unwrap();
        std::fs::write(dsh.join("AGENTS.md"), "r").unwrap();
        std::fs::write(dsh.join("SECRET.txt"), "credential").unwrap();
        std::fs::write(dsh.join("skills").join("ok").join("SKILL.md"), "s").unwrap();
        std::fs::write(
            dsh.join("skills")
                .join("ok")
                .join("node_modules")
                .join("dep.js"),
            "d",
        )
        .unwrap();
        std::fs::write(dsh.join("skills").join("hidden").join(".env"), "k=1").unwrap();

        let cfg = SyncConfig {
            api_base: "http://127.0.0.1:1".into(),
            instance_token: "t".into(),
            vault: vault.clone(),
            dsh_home: dsh.clone(),
        };
        let mut skipped = 0;
        let ids: Vec<String> = collect_entries(&cfg, &mut skipped)
            .into_iter()
            .map(|entry| entry.id)
            .collect();
        assert!(ids.contains(&"keep.md".to_owned()), "普通笔记应收录");
        assert!(
            !ids.iter().any(|id| id.contains("-conflict-")),
            "冲突安全网副本不上传"
        );
        assert!(ids.contains(&"AGENTS.md".to_owned()));
        assert!(
            ids.iter().any(|id| id == "skills/ok/SKILL.md"),
            "skills 文件应收录，实际 {ids:?}"
        );
        assert!(!ids.iter().any(|id| id.contains(".hidden")), "隐藏文件排除");
        assert!(!ids.iter().any(|id| id.contains(".trash")), ".trash 排除");
        assert!(
            !ids.iter().any(|id| id.ends_with(".txt")),
            "非 md 笔记排除（含 STATE_FILE 不受影响）"
        );
        assert!(
            !ids.iter().any(|id| id.contains("node_modules")),
            "node_modules 排除"
        );
        assert!(
            !ids.iter().any(|id| id.contains("SECRET")),
            "白名单外文件不上传（凭据绝缘）"
        );
        assert!(
            !ids.iter().any(|id| id.contains(".env")),
            "隐藏 skills 文件排除"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }
}
