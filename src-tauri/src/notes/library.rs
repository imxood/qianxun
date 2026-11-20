//! 笔记域扩展（B1 0.3）：全文检索 / 回收站 / 图片资源。
//!
//! 复用 commands 的文件安全助手（vault_root/note_path/meta_from_file 等），
//! 不重复造路径校验。检索逐篇读正文（单篇 1MiB 上限）；回收站只操作 `.trash/`；
//! 图片落 `assets/` 并返回库内相对路径供 Markdown 插入，预览经 read_asset 取字节。

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::atomic;
use crate::error::{Error, Result};

use super::commands::{
    collect_notes, excerpt_of, meta_from_file, note_path, read_head, sanitize_title,
    strip_frontmatter, vault_root, NoteMeta,
};

/// 全文检索单篇读取上限：长笔记只搜前 1MiB，避免千篇 × 全文的内存放大。
const SEARCH_READ_CAP: u64 = 1024 * 1024;
/// 单个图片资源上限（对齐同步 blob 通道的 16MiB 请求体上限）。
const ASSET_CAP: usize = 16 * 1024 * 1024;
/// 回收站目录（与 notes_delete / sync remote 一致）。
const TRASH_DIR: &str = ".trash";
/// 图片资源目录。
const ASSETS_DIR: &str = "assets";

/// 全文检索命中项。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NoteSearchHit {
    pub path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub updated: i64,
    /// 命中片段：body 命中取命中处前后约 30 字，否则取正文摘要。
    pub snippet: String,
    /// 命中字段：title / tags / body。
    pub field: String,
}

/// 全文检索：title + tags + body（本地库扫描，非服务端端点）。
///
/// `async` + `spawn_blocking`：千篇级扫描搬离主线程，避免卡 UI（docs/18 C3）。
/// 空查询返回空集（前端空查询时直接展示 notes_list 全量）。
#[tauri::command]
pub async fn notes_search(vault: String, query: String) -> Result<Vec<NoteSearchHit>> {
    tauri::async_runtime::spawn_blocking(move || search_inner(&vault, &query))
        .await
        .map_err(|cause| Error::Notes(format!("检索任务失败：{cause}")))?
}

fn search_inner(vault: &str, query: &str) -> Result<Vec<NoteSearchHit>> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let root = vault_root(vault)?;
    let mut metas = Vec::new();
    collect_notes(&root, &root, &mut metas)?;
    let mut hits = Vec::new();
    for meta in metas {
        let file = root.join(&meta.path);
        let text = read_capped(&file, SEARCH_READ_CAP);
        let body = strip_frontmatter(&text);
        if meta.title.to_lowercase().contains(&q) {
            hits.push(NoteSearchHit {
                path: meta.path,
                title: meta.title,
                tags: meta.tags,
                updated: meta.updated,
                snippet: excerpt_of(body),
                field: "title".to_owned(),
            });
            continue;
        }
        if meta.tags.iter().any(|tag| tag.to_lowercase().contains(&q)) {
            hits.push(NoteSearchHit {
                path: meta.path,
                title: meta.title,
                tags: meta.tags,
                updated: meta.updated,
                snippet: excerpt_of(body),
                field: "tags".to_owned(),
            });
            continue;
        }
        if let Some(snippet) = search_snippet(body, &q) {
            hits.push(NoteSearchHit {
                path: meta.path,
                title: meta.title,
                tags: meta.tags,
                updated: meta.updated,
                snippet,
                field: "body".to_owned(),
            });
        }
    }
    hits.sort_by_key(|hit| Reverse(hit.updated));
    Ok(hits)
}

/// 读取至多 `cap` 字节（截断不影响检索：超长正文只搜前段）。
fn read_capped(path: &Path, cap: u64) -> String {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = file.by_ref().take(cap).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// 正文命中片段：命中处前后约 30 字符，压平空白便于单行展示。
pub(crate) fn search_snippet(body: &str, q_lower: &str) -> Option<String> {
    if q_lower.is_empty() {
        return None;
    }
    let lower = body.to_lowercase();
    let byte_idx = lower.find(q_lower)?;
    let char_idx = lower[..byte_idx].chars().count();
    let chars: Vec<char> = body.chars().collect();
    let start = char_idx.saturating_sub(30);
    let end = (char_idx + q_lower.chars().count() + 30).min(chars.len());
    let window: String = chars[start..end].iter().collect();
    let mut snippet = window.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        snippet = format!("…{snippet}");
    }
    if end < chars.len() {
        snippet = format!("{snippet}…");
    }
    Some(snippet)
}

/// 列出回收站（`.trash/`）内的软删笔记，最近删除优先。
#[tauri::command]
pub async fn notes_trash_list(vault: String) -> Result<Vec<NoteMeta>> {
    tauri::async_runtime::spawn_blocking(move || trash_list_inner(&vault))
        .await
        .map_err(|cause| Error::Notes(format!("回收站扫描任务失败：{cause}")))?
}

fn trash_list_inner(vault: &str) -> Result<Vec<NoteMeta>> {
    let root = vault_root(vault)?;
    let trash = root.join(TRASH_DIR);
    let mut out = Vec::new();
    if !trash.is_dir() {
        return Ok(out);
    }
    let entries = std::fs::read_dir(&trash)
        .map_err(|cause| Error::Notes(format!("遍历回收站失败：{cause}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_file() || !name.to_lowercase().ends_with(".md") {
            continue;
        }
        let text = read_head(&path);
        if let Ok(meta) = meta_from_file(&path, &root, &text) {
            out.push(meta);
        }
    }
    out.sort_by_key(|note| Reverse(note.updated));
    Ok(out)
}

/// 回收站路径校验：必须位于 `.trash/` 内，再走通用越界防护。
pub(crate) fn trash_path(vault: &str, path: &str) -> Result<PathBuf> {
    let norm = path.replace('\\', "/");
    if !norm.starts_with(".trash/") {
        return Err(Error::Notes(format!("非法回收站路径：{path}")));
    }
    note_path(vault, path)
}

/// 恢复软删笔记：移回库根，去掉删除时加的时间戳前缀；重名则加 `-restored`。
#[tauri::command]
pub fn notes_restore(vault: String, path: String) -> Result<NoteMeta> {
    let root = vault_root(&vault)?;
    let file = trash_path(&vault, &path)?;
    let name = file
        .file_name()
        .map(|text| text.to_string_lossy().into_owned())
        .unwrap_or_else(|| "note.md".to_owned());
    let restored = restored_name(&name);
    let mut target = root.join(&restored);
    if target.exists() {
        let stem = Path::new(&restored)
            .file_stem()
            .map(|text| text.to_string_lossy().into_owned())
            .unwrap_or_else(|| "note".to_owned());
        let ext = Path::new(&restored)
            .extension()
            .map(|text| format!(".{}", text.to_string_lossy()))
            .unwrap_or_default();
        target = root.join(format!("{stem}-restored{ext}"));
        if target.exists() {
            let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
            target = root.join(format!("{stem}-restored-{stamp}{ext}"));
        }
    }
    std::fs::rename(&file, &target)
        .map_err(|cause| Error::Notes(format!("恢复笔记失败：{cause}")))?;
    let text = std::fs::read_to_string(&target)
        .map_err(|cause| Error::Notes(format!("回读笔记失败：{cause}")))?;
    meta_from_file(&target, &root, &text)
}

/// 还原文件名：去掉 `notes_delete` 的 `<14位时间戳>-` 或远端删除备份的
/// `remote-<14位时间戳>-` 前缀；无前缀则原样返回。
pub(crate) fn restored_name(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("remote-") {
        if let Some(stripped) = strip_stamp(rest) {
            return stripped;
        }
    }
    strip_stamp(name).unwrap_or_else(|| name.to_owned())
}

fn strip_stamp(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() > 15 && bytes[..14].iter().all(u8::is_ascii_digit) && bytes[14] == b'-' {
        Some(text[15..].to_owned())
    } else {
        None
    }
}

/// 彻底删除回收站内的一篇（硬删，前端需二次确认）。
#[tauri::command]
pub fn notes_purge(vault: String, path: String) -> Result<()> {
    let file = trash_path(&vault, &path)?;
    std::fs::remove_file(&file).map_err(|cause| Error::Notes(format!("彻底删除失败：{cause}")))
}

/// 保存图片资源到 `assets/`，返回库内相对路径（供 `![](assets/…)` 插入）。
///
/// 本地附件通道：同步白名单只含 `*.md`，图片暂不随同步流转（移交项）。
#[tauri::command]
pub fn notes_save_asset(vault: String, name: String, bytes: Vec<u8>) -> Result<String> {
    if bytes.is_empty() {
        return Err(Error::Notes("图片内容为空".to_owned()));
    }
    if bytes.len() > ASSET_CAP {
        return Err(Error::Notes("图片超过 16MiB 上限".to_owned()));
    }
    let root = vault_root(&vault)?;
    let dir = root.join(ASSETS_DIR);
    std::fs::create_dir_all(&dir)
        .map_err(|cause| Error::Notes(format!("建资源目录失败：{cause}")))?;
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
    let filename = asset_filename(&name, &stamp);
    let file = dir.join(&filename);
    atomic::write(&file, &bytes).map_err(|cause| Error::Notes(format!("保存图片失败：{cause}")))?;
    Ok(format!("{ASSETS_DIR}/{filename}"))
}

/// 资源文件名：`<时间戳>-<安全化主名>.<小写扩展名>`；扩展名缺失/非法回退 png。
pub(crate) fn asset_filename(name: &str, stamp: &str) -> String {
    let path = Path::new(name);
    let ext = path
        .extension()
        .map(|text| text.to_string_lossy().to_lowercase())
        .filter(|text| {
            !text.is_empty() && text.len() <= 5 && text.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| "png".to_owned());
    let stem = path
        .file_stem()
        .map(|text| text.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_owned());
    format!("{stamp}-{}.{ext}", sanitize_title(&stem))
}

/// 读取图片资源字节（仅限 `assets/` 内）：预览侧转 data: URL 展示。
///
/// assetProtocol scope 仅覆盖截图临时目录，库内资源不在其列，故走 IPC 取字节。
#[tauri::command]
pub fn notes_read_asset(vault: String, path: String) -> Result<Vec<u8>> {
    let norm = path.replace('\\', "/");
    if !norm.starts_with("assets/") {
        return Err(Error::Notes(format!("非法资源路径：{path}")));
    }
    let file = note_path(&vault, &path)?;
    let stat = std::fs::metadata(&file)
        .map_err(|cause| Error::Notes(format!("读资源属性失败：{cause}")))?;
    if stat.len() > ASSET_CAP as u64 {
        return Err(Error::Notes("资源超过 16MiB 上限".to_owned()));
    }
    std::fs::read(&file).map_err(|cause| Error::Notes(format!("读资源失败：{cause}")))
}

#[cfg(test)]
mod tests {
    use super::super::commands::notes_delete;
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_vault(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("qx-notes-lib-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建库目录");
        dir
    }

    fn vault_str(dir: &Path) -> String {
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn 还原文件名去时间戳前缀() {
        assert_eq!(restored_name("20261114010101-a.md"), "a.md");
        assert_eq!(restored_name("remote-20261114010101-b.md"), "b.md");
        assert_eq!(restored_name("plain.md"), "plain.md");
        assert_eq!(restored_name("2026.md"), "2026.md");
    }

    #[test]
    fn 资源文件名安全化() {
        assert_eq!(
            asset_filename("截图 2026.PNG", "20261117000000"),
            "20261117000000-截图-2026.png"
        );
        assert_eq!(asset_filename("---.png", "s"), "s-note.png");
        assert_eq!(asset_filename("noext", "s"), "s-noext.png");
    }

    #[test]
    fn 命中片段与未命中() {
        let hit = search_snippet("前面文字。关键词在这里。后面文字", "关键词").expect("应命中");
        assert!(hit.contains("关键词"), "片段应含命中词，实际 {hit}");
        assert!(search_snippet("abc", "xyz").is_none());
        assert!(search_snippet("abc", "").is_none());
    }

    #[test]
    fn 检索覆盖标题标签正文() {
        let dir = temp_vault("search");
        let vault = vault_str(&dir);
        std::fs::write(
            dir.join("title.md"),
            "---\ntitle: 检索标题\ntags: []\n---\n\n无关正文",
        )
        .expect("写 title");
        std::fs::write(
            dir.join("tag.md"),
            "---\ntitle: T\ntags: [检索标签]\n---\n\n无关正文",
        )
        .expect("写 tag");
        std::fs::write(
            dir.join("body.md"),
            "---\ntitle: B\ntags: []\n---\n\n这里有检索词正文",
        )
        .expect("写 body");
        std::fs::write(dir.join("none.md"), "---\ntitle: N\ntags: []\n---\n\n无关")
            .expect("写 none");

        let hits = search_inner(&vault, "检索").expect("检索应成功");
        assert_eq!(hits.len(), 3, "应命中 3 篇，实际 {hits:?}");
        let field = |name: &str| {
            hits.iter()
                .find(|hit| hit.path == name)
                .map(|hit| hit.field.clone())
                .unwrap_or_default()
        };
        assert_eq!(field("title.md"), "title");
        assert_eq!(field("tag.md"), "tags");
        assert_eq!(field("body.md"), "body");
        assert!(hits.iter().all(|hit| hit.path != "none.md"));
        assert!(search_inner(&vault, "  ").expect("空查询").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 回收站删除恢复彻底删除() {
        let dir = temp_vault("trash");
        let vault = vault_str(&dir);
        std::fs::write(dir.join("a.md"), "---\ntitle: A\ntags: []\n---\n\n正文").expect("写 A");

        notes_delete(vault.clone(), "a.md".into()).expect("软删");
        let trash = trash_list_inner(&vault).expect("列回收站");
        assert_eq!(trash.len(), 1);
        assert!(
            trash[0].path.starts_with(".trash/"),
            "路径应在回收站，实际 {}",
            trash[0].path
        );
        assert!(!dir.join("a.md").exists(), "原文件应已移走");

        let meta = notes_restore(vault.clone(), trash[0].path.clone()).expect("恢复");
        assert_eq!(meta.path, "a.md", "恢复应去时间戳前缀回到原名");
        assert!(dir.join("a.md").exists());
        assert!(trash_list_inner(&vault).expect("列回收站").is_empty());

        notes_delete(vault.clone(), "a.md".into()).expect("再软删");
        let trash = trash_list_inner(&vault).expect("列回收站");
        notes_purge(vault.clone(), trash[0].path.clone()).expect("彻底删除");
        assert!(trash_list_inner(&vault).expect("列回收站").is_empty());
        assert!(!dir.join("a.md").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 恢复重名加后缀不覆盖() {
        let dir = temp_vault("restore-collision");
        let vault = vault_str(&dir);
        std::fs::write(dir.join("a.md"), "---\ntitle: 现\ntags: []\n---\n\n现正文").expect("写现");
        std::fs::create_dir_all(dir.join(".trash")).expect("建回收站");
        std::fs::write(
            dir.join(".trash/20261114010101-a.md"),
            "---\ntitle: 旧\ntags: []\n---\n\n旧正文",
        )
        .expect("写旧");

        let meta = notes_restore(vault, ".trash/20261114010101-a.md".into()).expect("恢复");
        assert_eq!(meta.path, "a-restored.md");
        let current = std::fs::read_to_string(dir.join("a.md")).expect("读现");
        assert!(current.contains("现正文"), "重名时原文件不得被覆盖");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 资源保存与读取() {
        let dir = temp_vault("asset");
        let vault = vault_str(&dir);
        let rel = notes_save_asset(vault.clone(), "pic.png".into(), vec![1, 2, 3]).expect("保存");
        assert!(
            rel.starts_with("assets/") && rel.ends_with("-pic.png"),
            "实际 {rel}"
        );
        assert!(dir.join(&rel).is_file());
        let bytes = notes_read_asset(vault.clone(), rel).expect("读取");
        assert_eq!(bytes, vec![1, 2, 3]);

        assert!(
            notes_save_asset(vault.clone(), "x.png".into(), vec![]).is_err(),
            "空内容应拒"
        );
        assert!(
            notes_save_asset(vault.clone(), "x.png".into(), vec![0u8; ASSET_CAP + 1]).is_err(),
            "超限应拒"
        );
        assert!(
            notes_read_asset(vault.clone(), "../escape.png".into()).is_err(),
            "越界应拒"
        );
        assert!(
            notes_read_asset(vault, "a.md".into()).is_err(),
            "非 assets 应拒"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 回收站命令拒绝库外路径() {
        let dir = temp_vault("trash-guard");
        let vault = vault_str(&dir);
        std::fs::write(dir.join("a.md"), "x").expect("写 A");
        assert!(
            notes_purge(vault.clone(), "a.md".into()).is_err(),
            "非回收站路径应拒"
        );
        assert!(notes_restore(vault, "../x.md".into()).is_err(), "越界应拒");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
