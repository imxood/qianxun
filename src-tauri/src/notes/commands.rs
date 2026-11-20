//! 笔记域 IPC 命令：清单 / 读 / 原子写 / 新建 / 删除。

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::atomic;
use crate::error::{Error, Result};

/// 笔记元数据（列表项）。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NoteMeta {
    /// 相对于库目录的路径（正斜杠）。
    pub path: String,
    pub title: String,
    pub tags: Vec<String>,
    /// 正文首行摘要（跳过标题行，截断 80 字符），列表第二行展示。
    pub excerpt: String,
    /// 文件修改时间（毫秒时间戳）。
    pub updated: i64,
    pub size: u64,
    /// 文件夹路径（frontmatter `folder:`，'' = 库根；B4 三端契约）。
    pub folder: String,
    /// 置顶（frontmatter `pinned: true`；B4 三端契约）。
    pub pinned: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NoteContent {
    pub meta: NoteMeta,
    pub body: String,
}

/// notes_save 的返回（乐观并发，tag = "outcome"）：
/// - `saved`：正常落盘，meta 为新版本；
/// - `conflict`：磁盘 mtime 与调用方持有的 `expectedUpdated` 不符（典型：
///   agent 的 note_write 桥工具绕过 IPC 直写文件），拒绝覆盖——用户提交的
///   内容完整写入同目录冲突副本，`current` 为磁盘上的现内容。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", tag = "outcome")]
pub enum NoteSaveResult {
    Saved {
        meta: NoteMeta,
    },
    Conflict {
        current: NoteContent,
        /// 冲突副本相对库目录的路径（用户编辑内容的完整快照，绝不丢数据）。
        backup_path: String,
    },
}

/// 列出库内全部 Markdown 笔记（walk 一层子目录即可满足当前需求；深层递归也做）。
///
/// `async` + `spawn_blocking`（docs/18 C3）：Tauri v2 中非 async 命令在**主线程**
/// 执行，而本命令要遍历整个库并逐篇读文件头——笔记页每次聚焦/保存后都会调它，
/// 1000 篇规模下会周期性卡住 UI。搬到阻塞线程池后主线程不再被占。
#[tauri::command]
pub async fn notes_list(vault: String) -> Result<Vec<NoteMeta>> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = vault_root(&vault)?;
        let mut notes = Vec::new();
        collect_notes(&root, &root, &mut notes)?;
        // 最近修改优先。
        notes.sort_by_key(|note| Reverse(note.updated));
        Ok(notes)
    })
    .await
    .map_err(|cause| Error::Notes(format!("清单扫描任务失败：{cause}")))?
}

/// 读取一篇笔记（正文 + 元数据）。
#[tauri::command]
pub fn notes_read(vault: String, path: String) -> Result<NoteContent> {
    let file = note_path(&vault, &path)?;
    let text = std::fs::read_to_string(&file)
        .map_err(|cause| Error::Notes(format!("读笔记失败：{cause}")))?;
    let meta = meta_from_file(&file, &vault_root(&vault)?, &text)?;
    // 元数据里的正文剥去 frontmatter。
    let body = strip_frontmatter(&text).to_owned();
    Ok(NoteContent { meta, body })
}

/// 原子保存：结构化元数据 + 纯正文，由 Rust 统一拼装 frontmatter。
/// 读（剥）/写（拼）两侧同一实现，杜绝「首存丢元数据」的契约裂缝；
/// 已有的 created 字段原样保留（用户建笔记日期不因编辑而变）。
///
/// B4：`folder`/`pinned` 可选——未传（None）保留磁盘现值，传入则覆盖
/// （文件夹移动/置顶开关 = 改字段后正常 save+sync，默认不改既有行为）。
///
/// 乐观并发（R0 三方覆盖防护）：`expected_updated` 为调用方最后一次读到
/// 的文件 mtime（毫秒，即 NoteMeta.updated）。传入且与磁盘当前 mtime 不符
/// 时**拒绝覆盖**：提交内容写入冲突副本，返回磁盘现内容——这是唯一闸口，
/// 因为 agent 的 note_write 工具绕过 IPC 直接写文件（bridge/assets/index.js），
/// 前端持有的 mtime 一过期就会被这里拦住。传 None 保持旧行为（直接保存）。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn notes_save(
    vault: String,
    path: String,
    title: String,
    tags: Vec<String>,
    body: String,
    expected_updated: Option<i64>,
    folder: Option<String>,
    pinned: Option<bool>,
) -> Result<NoteSaveResult> {
    let file = note_path(&vault, &path)?;
    let root = vault_root(&vault)?;
    let existing_text = std::fs::read_to_string(&file).unwrap_or_default();
    let existing_fm = parse_frontmatter_full(&existing_text);
    let eff_folder = match folder {
        Some(text) => normalize_folder(&text),
        None => existing_fm
            .as_ref()
            .map(|fm| fm.folder.clone())
            .unwrap_or_default(),
    };
    let eff_pinned = pinned.unwrap_or_else(|| existing_fm.as_ref().is_some_and(|fm| fm.pinned));
    if let Some(expected) = expected_updated {
        let actual = file_mtime_ms(&file)?;
        if actual != expected {
            let text = std::fs::read_to_string(&file)
                .map_err(|cause| Error::Notes(format!("读笔记失败：{cause}")))?;
            let current = NoteContent {
                meta: meta_from_file(&file, &root, &text)?,
                body: strip_frontmatter(&text).to_owned(),
            };
            // 冲突副本与正文同源：created 取磁盘现文件（created 语义不随编辑变）。
            let created = frontmatter_field(&text, "created");
            let content = compose_frontmatter_full(
                &title,
                &tags,
                created.as_deref(),
                &eff_folder,
                eff_pinned,
                &body,
            );
            let backup = conflict_backup_path(&file);
            atomic::write(&backup, content.as_bytes())
                .map_err(|cause| Error::Notes(format!("写冲突副本失败：{cause}")))?;
            let backup_path = backup
                .strip_prefix(&root)
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| backup.to_string_lossy().into_owned());
            return Ok(NoteSaveResult::Conflict {
                current,
                backup_path,
            });
        }
    }
    let created = frontmatter_field(&existing_text, "created");
    let content = compose_frontmatter_full(
        &title,
        &tags,
        created.as_deref(),
        &eff_folder,
        eff_pinned,
        &body,
    );
    atomic::write(&file, content.as_bytes())
        .map_err(|cause| Error::Notes(format!("写笔记失败：{cause}")))?;
    let text = std::fs::read_to_string(&file)
        .map_err(|cause| Error::Notes(format!("回读笔记失败：{cause}")))?;
    Ok(NoteSaveResult::Saved {
        meta: meta_from_file(&file, &root, &text)?,
    })
}

/// 文件修改时间（毫秒）；语义与 `meta_from_file` 的 updated 一致。
fn file_mtime_ms(file: &Path) -> Result<i64> {
    let stat = std::fs::metadata(file)
        .map_err(|cause| Error::Notes(format!("读文件属性失败：{cause}")))?;
    Ok(stat
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|span| span.as_millis() as i64)
        .unwrap_or(0))
}

/// 冲突副本路径：同目录 `<原文去 .md>-conflict-<yyyymmddHHMMSS>.md`。
/// 秒级时间戳足够——冲突是低频事件，且副本本身允许同名覆盖前一副本。
fn conflict_backup_path(file: &Path) -> PathBuf {
    let stem = file
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "note".to_owned());
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    file.with_file_name(format!("{stem}-conflict-{stamp}.md"))
}

/// 新建笔记：文件名 = 时间戳 slug（防重），带 frontmatter 模板。返回相对路径。
/// B4：`folder` 可选——非空时写入 frontmatter（文件夹树新建子笔记用）。
#[tauri::command]
pub fn notes_create(vault: String, title: String, folder: Option<String>) -> Result<NoteMeta> {
    let root = vault_root(&vault)?;
    let safe_title = sanitize_title(&title);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let file = root.join(format!("{stamp}-{safe_title}.md"));
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let folder = folder
        .map(|text| normalize_folder(&text))
        .unwrap_or_default();
    let content = compose_frontmatter_full(&title, &[], Some(&date), &folder, false, "");
    atomic::write(&file, content.as_bytes())
        .map_err(|cause| Error::Notes(format!("建笔记失败：{cause}")))?;
    let text = std::fs::read_to_string(&file)
        .map_err(|cause| Error::Notes(format!("回读笔记失败：{cause}")))?;
    meta_from_file(&file, &root, &text)
}

/// 删除笔记（移入库内 .trash/ 而非硬删，误删可救）。
#[tauri::command]
pub fn notes_delete(vault: String, path: String) -> Result<()> {
    let file = note_path(&vault, &path)?;
    let root = vault_root(&vault)?;
    let trash = root.join(".trash");
    std::fs::create_dir_all(&trash)
        .map_err(|cause| Error::Notes(format!("建回收目录失败：{cause}")))?;
    let name = file
        .file_name()
        .map(|text| text.to_string_lossy().into_owned())
        .unwrap_or_else(|| "note.md".to_owned());
    let target = trash.join(format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%d%H%M%S"),
        name
    ));
    std::fs::rename(&file, &target)
        .map_err(|cause| Error::Notes(format!("删笔记失败：{cause}")))?;
    Ok(())
}

/// 初始化（或校验）笔记库目录：不存在则创建默认位置（文档\千寻笔记）。
/// 显式传目录则用它（用户自选位置）。返回库目录绝对路径。
#[tauri::command]
pub fn notes_init(vault: Option<String>) -> Result<String> {
    let root = match vault {
        Some(text) if !text.trim().is_empty() => PathBuf::from(text.trim()),
        _ => dirs::document_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
            .join("千寻笔记"),
    };
    std::fs::create_dir_all(&root)
        .map_err(|cause| Error::Notes(format!("建笔记库失败：{cause}")))?;
    Ok(root.to_string_lossy().into_owned())
}

// ---- 内部 ----

pub(crate) fn vault_root(vault: &str) -> Result<PathBuf> {
    let root = PathBuf::from(vault);
    if !root.is_dir() {
        return Err(Error::Notes(format!("笔记库目录不存在：{vault}")));
    }
    Ok(root)
}

/// 相对路径 → 库内绝对路径（拒绝越界：`..` 与绝对路径）。
pub(crate) fn note_path(vault: &str, relative: &str) -> Result<PathBuf> {
    let root = vault_root(vault)?;
    if Path::new(relative).is_absolute() || relative.split(['/', '\\']).any(|part| part == "..") {
        return Err(Error::Notes(format!("非法笔记路径：{relative}")));
    }
    let file = root.join(relative);
    if !file.is_file() {
        return Err(Error::Notes(format!("笔记不存在：{relative}")));
    }
    Ok(file)
}

/// 清单扫描时读取单篇的上限（docs/18 C3）。
///
/// 摘要只需要 frontmatter + 正文开头几十字节，但旧实现为了算 80 字摘要
/// 把**整篇**读进内存——一篇 5MB 的长笔记就是 5MB 的分配 × N 篇。
/// 超限后只读前 `EXCERPT_READ_CAP` 字节：摘要与 title 的来源都在文件头，
/// 截断不影响清单正确性（正文要读时走 notes_read，那条路不截断）。
const EXCERPT_READ_CAP: u64 = 64 * 1024;

/// 读取清单所需的文件头（最多 `EXCERPT_READ_CAP` 字节）。
pub(crate) fn read_head(path: &Path) -> String {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    // 读超量会返回 io::ErrorKind::UnexpectedEof，取已读部分即可。
    let _ = file.by_ref().take(EXCERPT_READ_CAP).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

pub(crate) fn collect_notes(root: &Path, dir: &Path, out: &mut Vec<NoteMeta>) -> Result<()> {
    let entries =
        std::fs::read_dir(dir).map_err(|cause| Error::Notes(format!("遍历笔记库失败：{cause}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_notes(root, &path, out)?;
        } else if name.to_lowercase().ends_with(".md") {
            let text = read_head(&path);
            if let Ok(meta) = meta_from_file(&path, root, &text) {
                out.push(meta);
            }
        }
    }
    Ok(())
}

/// 从文件 + 文本解析元数据（无 frontmatter 时 title = 文件名）。
pub(crate) fn meta_from_file(file: &Path, root: &Path, text: &str) -> Result<NoteMeta> {
    let relative = file
        .strip_prefix(root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file.to_string_lossy().into_owned());
    let stat = std::fs::metadata(file)
        .map_err(|cause| Error::Notes(format!("读文件属性失败：{cause}")))?;
    let updated = stat
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|span| span.as_millis() as i64)
        .unwrap_or(0);
    let parsed = parse_frontmatter_full(text);
    let title = parsed
        .as_ref()
        .map(|fm| fm.title.clone())
        .unwrap_or_else(|| {
            file.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| relative.clone())
        });
    let tags = parsed
        .as_ref()
        .map(|fm| fm.tags.clone())
        .unwrap_or_default();
    let folder = parsed
        .as_ref()
        .map(|fm| fm.folder.clone())
        .unwrap_or_default();
    let pinned = parsed.as_ref().is_some_and(|fm| fm.pinned);
    Ok(NoteMeta {
        path: relative,
        title,
        tags,
        excerpt: excerpt_of(strip_frontmatter(text)),
        updated,
        size: stat.len(),
        folder,
        pinned,
    })
}

/// 正文首行摘要：跳过空行与 Markdown 标题行，截断 80 字符。
pub(crate) fn excerpt_of(body: &str) -> String {
    let first = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or_default();
    if first.chars().count() <= 80 {
        first.to_owned()
    } else {
        let head: String = first.chars().take(80).collect();
        format!("{head}…")
    }
}

/// frontmatter 全量字段（B4：folder/pinned 三端契约）。
pub(crate) struct Frontmatter {
    pub title: String,
    pub tags: Vec<String>,
    pub folder: String,
    pub pinned: bool,
}

/// 轻量 frontmatter 解析：`---` 开头块内的 `title:` 与 `tags: [a, b]`。
/// pub(crate)：同步层（sync::remote）push 侧复用，从文件内容取 title/tags。
/// 仅测试链路使用（非测试构建里无调用方）→ 限定 cfg(test)，避免 dead_code 门禁红。
#[cfg(test)]
pub(crate) fn parse_frontmatter(text: &str) -> Option<(String, Vec<String>)> {
    let full = parse_frontmatter_full(text)?;
    Some((full.title, full.tags))
}

/// 全量解析（title/tags/folder/pinned）：仅读 `---` 块内行，正文同名行不泄漏。
/// folder 归一化（去空段/./..）；pinned 仅字面 `true`（忽略大小写）为真。
pub(crate) fn parse_frontmatter_full(text: &str) -> Option<Frontmatter> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let block = &rest[..end];
    let mut title = None;
    let mut tags = Vec::new();
    let mut folder = String::new();
    let mut pinned = false;
    for line in block.lines() {
        if let Some(value) = line.strip_prefix("title:") {
            title = Some(value.trim().trim_matches('"').trim_matches('\'').to_owned());
        } else if let Some(value) = line.strip_prefix("tags:") {
            let inner = value.trim().trim_start_matches('[').trim_end_matches(']');
            tags = inner
                .split(',')
                .map(|tag| tag.trim().trim_matches('"').trim_matches('\'').to_owned())
                .filter(|tag| !tag.is_empty())
                .collect();
        } else if let Some(value) = line.strip_prefix("folder:") {
            folder = normalize_folder(value.trim().trim_matches('"').trim_matches('\''));
        } else if let Some(value) = line.strip_prefix("pinned:") {
            pinned = value.trim().eq_ignore_ascii_case("true");
        }
    }
    title.map(|text| Frontmatter {
        title: text,
        tags,
        folder,
        pinned,
    })
}

/// 文件夹路径归一化：按 / 与 \ 分段，去空白/空段/./..，正斜杠连接。
/// 与前端 lib/notes/tree.ts normalizeFolder 同语义（三端一致的 PC 侧）。
pub(crate) fn normalize_folder(input: &str) -> String {
    input
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// pub(crate)：同步层 push 侧复用，body 只发剥去 frontmatter 的 markdown 正文。
pub(crate) fn strip_frontmatter(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("---\n") else {
        return text;
    };
    match rest.find("\n---") {
        Some(end) => rest[end + 4..].trim_start_matches('\n'),
        None => text,
    }
}

/// 取 frontmatter 中的单值字段（如 created），不含 title/tags 的通用读取。
fn frontmatter_field(text: &str, key: &str) -> Option<String> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let prefix = format!("{key}:");
    rest[..end].lines().find_map(|line| {
        line.strip_prefix(&prefix)
            .map(|value| value.trim().to_owned())
    })
}

/// 拼装 frontmatter + 正文：与 parse_frontmatter 同源语义（单测互逆）。
/// 单值字段压平换行防止破坏块结构；tags 用逗号分隔的字面列表。
/// pub(crate)：同步层 pull 侧复用，把服务端 title/tags compose 回 frontmatter。
/// 仅测试链路使用（非测试构建里无调用方）→ 限定 cfg(test)，避免 dead_code 门禁红。
#[cfg(test)]
pub(crate) fn compose_frontmatter(
    title: &str,
    tags: &[String],
    created: Option<&str>,
    body: &str,
) -> String {
    compose_frontmatter_full(title, tags, created, "", false, body)
}

/// 全量拼装（B4）：folder 非空才写 `folder:`，pinned 为真才写 `pinned: true`
/// （保持 B0 文件形态：无文件夹/未置顶的笔记 frontmatter 不增行）。
pub(crate) fn compose_frontmatter_full(
    title: &str,
    tags: &[String],
    created: Option<&str>,
    folder: &str,
    pinned: bool,
    body: &str,
) -> String {
    let flat_title = title.replace(['\n', '\r'], " ");
    let safe_tags: Vec<String> = tags
        .iter()
        .map(|tag| {
            tag.replace(['\n', '\r', ',', '[', ']'], " ")
                .trim()
                .to_owned()
        })
        .filter(|tag| !tag.is_empty())
        .collect();
    let mut front = format!(
        "---\ntitle: {flat_title}\ntags: [{}]\n",
        safe_tags.join(", ")
    );
    if let Some(date) = created {
        front.push_str(&format!("created: {date}\n"));
    }
    let folder = normalize_folder(folder);
    if !folder.is_empty() {
        front.push_str(&format!("folder: {folder}\n"));
    }
    if pinned {
        front.push_str("pinned: true\n");
    }
    front.push_str("---\n\n");
    front.push_str(body);
    front
}

/// 文件名安全化：仅保留字母数字/汉字/连字符。
pub(crate) fn sanitize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "note".to_owned()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter解析标题与标签() {
        let text = "---\ntitle: 我的笔记\ntags: [\"rust\", 工具]\ncreated: 2026-09-03\n---\n\n正文";
        let (title, tags) = parse_frontmatter(text).expect("应解析");
        assert_eq!(title, "我的笔记");
        assert_eq!(tags, vec!["rust".to_owned(), "工具".to_owned()]);
        assert_eq!(strip_frontmatter(text), "正文");

        assert_eq!(strip_frontmatter("无 frontmatter"), "无 frontmatter");
        assert!(parse_frontmatter("no frontmatter").is_none());
    }

    #[test]
    fn 拼装与解析互逆且保留created() {
        let tags = vec!["rust".to_owned(), "工具".to_owned()];
        let composed = compose_frontmatter("我的笔记", &tags, Some("2026-09-03"), "正文第一行");
        let (title, parsed_tags) = parse_frontmatter(&composed).expect("拼装结果应可解析");
        assert_eq!(title, "我的笔记");
        assert_eq!(parsed_tags, tags);
        assert_eq!(strip_frontmatter(&composed), "正文第一行");
        assert_eq!(
            frontmatter_field(&composed, "created").as_deref(),
            Some("2026-09-03")
        );

        // 换行/逗号等破坏块结构的字符被压平。
        let hostile = compose_frontmatter("a\nb", &["x,y".to_owned()], None, "body");
        assert!(hostile.starts_with("---\ntitle: a b\ntags: [x y]\n---\n\nbody"));
    }

    #[test]
    fn 标题安全化() {
        assert_eq!(sanitize_title("Hello World/2026!"), "Hello-World-2026");
        assert_eq!(sanitize_title("///"), "note");
    }

    #[test]
    fn 越界路径被拒绝() {
        let dir = std::env::temp_dir();
        let vault = dir.to_string_lossy().into_owned();
        assert!(note_path(&vault, "../escape.md").is_err());
        assert!(note_path(&vault, "Z:/abs.md").is_err());
        assert!(note_path(&vault, "definitely-missing.md").is_err());
    }

    /// docs/18 C3：清单只读文件头，不得把整篇长笔记拉进内存。
    #[test]
    fn 清单只读文件头且仍能取出摘要() {
        let dir = std::env::temp_dir().join("qx-notes-head-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建库目录");
        // 正文远大于上限：模拟一篇长笔记。
        let long_body = "长正文内容。".repeat(40_000); // ≈ 280KB > 64KB
        let content = format!(
            "---\ntitle: 长笔记\ntags: [\"测试\"]\ncreated: 2026-09-03\n---\n\n摘要首行。\n{long_body}"
        );
        let file = dir.join("long.md");
        std::fs::write(&file, &content).expect("写文件");

        let head = read_head(&file);
        assert!(
            head.len() as u64 <= EXCERPT_READ_CAP,
            "读取量必须被上限约束，实际 {} 字节",
            head.len()
        );
        // 关键：摘要与 title 的来源都在文件头，截断不影响清单正确性。
        let meta = meta_from_file(&file, &dir, &head).expect("应解析出元数据");
        assert_eq!(meta.title, "长笔记");
        assert!(meta.excerpt.contains("摘要首行"), "摘要应来自文件头");
        assert!(
            meta.size > EXCERPT_READ_CAP,
            "size 取真实文件大小而非读取量"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 清单扫描跳过隐藏目录与超长读取() {
        let dir = std::env::temp_dir().join("qx-notes-walk-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".trash")).expect("建库目录");
        std::fs::write(dir.join("a.md"), "---\ntitle: A\n---\n\n正文").expect("写 A");
        std::fs::write(dir.join(".trash/deleted.md"), "---\ntitle: 删\n---\n\nx")
            .expect("写回收站");
        std::fs::create_dir_all(dir.join("sub")).expect("建子目录");
        std::fs::write(dir.join("sub/b.md"), "---\ntitle: B\n---\n\n正文").expect("写 B");

        let mut out = Vec::new();
        collect_notes(&dir, &dir, &mut out).expect("遍历应成功");
        let titles: Vec<&str> = out.iter().map(|n| n.title.as_str()).collect();
        assert!(
            titles.contains(&"A") && titles.contains(&"B"),
            "应含 A 与 B"
        );
        assert!(!titles.contains(&"删"), ".trash 必须跳过");
        assert_eq!(out.len(), 2, "只应有 2 篇");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R0 乐观并发：mtime 不符 → 拒绝覆盖 + 冲突副本落地 + 返回磁盘现内容。
    #[test]
    fn 保存检测冲突并写副本() {
        let dir = std::env::temp_dir().join("qx-notes-conflict-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建库目录");
        let vault = dir.to_string_lossy().into_owned();
        std::fs::write(dir.join("a.md"), "---\ntitle: A\ntags: []\n---\n\n旧正文").expect("写 A");

        // expected=0 与任何真实 mtime 不符 → 冲突。
        let result = notes_save(
            vault.clone(),
            "a.md".into(),
            "A-我的编辑".into(),
            vec!["编辑".into()],
            "用户提交的正文".into(),
            Some(0),
            None,
            None,
        )
        .expect("保存应返回而不报错");
        let NoteSaveResult::Conflict {
            current,
            backup_path,
        } = result
        else {
            panic!("应判定冲突，实际 {result:?}");
        };
        assert_eq!(current.body, "旧正文", "current 应是磁盘现内容");
        assert_eq!(current.meta.title, "A");

        let backup_file = dir.join(&backup_path);
        assert!(backup_path.ends_with(".md") && backup_path.contains("conflict"));
        let backup_text = std::fs::read_to_string(&backup_file).expect("副本应存在");
        assert!(
            backup_text.contains("用户提交的正文") && backup_text.contains("A-我的编辑"),
            "副本必须完整保留用户提交内容"
        );

        // 磁盘原文件未被覆盖。
        let original = std::fs::read_to_string(dir.join("a.md")).expect("读原文件");
        assert!(original.contains("旧正文"), "冲突时原文件不得被覆盖");

        // 以真实 mtime 再存 → 正常落盘。
        let updated = file_mtime_ms(&dir.join("a.md")).expect("取 mtime");
        let result = notes_save(
            vault,
            "a.md".into(),
            "A".into(),
            vec![],
            "新正文".into(),
            Some(updated),
            None,
            None,
        )
        .expect("应保存成功");
        let NoteSaveResult::Saved { meta } = result else {
            panic!("应正常保存，实际 {result:?}");
        };
        assert!(meta.updated >= updated, "保存后 mtime 应前进");
        let final_text = std::fs::read_to_string(dir.join("a.md")).expect("读回");
        assert!(final_text.contains("新正文"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 兼容路径：不传 expectedUpdated 保持旧行为（直接保存）。
    #[test]
    fn 保存不带期望时直接落盘() {
        let dir = std::env::temp_dir().join("qx-notes-save-plain-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建库目录");
        let vault = dir.to_string_lossy().into_owned();
        std::fs::write(dir.join("b.md"), "---\ntitle: B\n---\n\nx").expect("写 B");
        let result = notes_save(
            vault,
            "b.md".into(),
            "B".into(),
            vec![],
            "正文".into(),
            None,
            None,
            None,
        )
        .expect("应保存成功");
        assert!(matches!(result, NoteSaveResult::Saved { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B4 契约①：folder/pinned 拼装与解析互逆；空 folder/未置顶不增行。
    #[test]
    fn folder与pinned拼装解析互逆() {
        let tags = vec!["rust".to_owned()];
        let composed = compose_frontmatter_full(
            "我的笔记",
            &tags,
            Some("2026-09-03"),
            "工作/项目",
            true,
            "正文",
        );
        let fm = parse_frontmatter_full(&composed).expect("应解析");
        assert_eq!(fm.title, "我的笔记");
        assert_eq!(fm.tags, tags);
        assert_eq!(fm.folder, "工作/项目");
        assert!(fm.pinned);
        assert_eq!(strip_frontmatter(&composed), "正文");
        assert_eq!(
            frontmatter_field(&composed, "created").as_deref(),
            Some("2026-09-03")
        );

        // 空 folder + 未置顶 → 与 B0 形态一致（不增行）。
        let plain = compose_frontmatter_full("T", &[], None, "", false, "b");
        assert_eq!(plain, "---\ntitle: T\ntags: []\n---\n\nb");
        let fm = parse_frontmatter_full(&plain).expect("应解析");
        assert_eq!(fm.folder, "");
        assert!(!fm.pinned);

        // pinned 仅字面 true；folder 归一化丢弃 .. 与空段（不做父级回退，防越界）。
        let text = "---\ntitle: X\nfolder: /a//b/../c\\\npinned: false\n---\n\nbody";
        let fm = parse_frontmatter_full(text).expect("应解析");
        assert_eq!(fm.folder, "a/b/c");
        assert!(!fm.pinned);
    }

    #[test]
    fn 文件夹路径归一化() {
        assert_eq!(normalize_folder(" 工作 / 项目 "), "工作/项目");
        assert_eq!(normalize_folder("a\\b\\c"), "a/b/c");
        assert_eq!(normalize_folder("/a//b/.././c/"), "a/b/c");
        assert_eq!(normalize_folder(""), "");
        assert_eq!(normalize_folder("///"), "");
    }

    /// B4：save 未传 folder/pinned 保留磁盘现值；传入则覆盖（移动/置顶）。
    #[test]
    fn 保存保留或覆盖folder与pinned() {
        let dir = std::env::temp_dir().join("qx-notes-folder-save-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建库目录");
        let vault = dir.to_string_lossy().into_owned();
        std::fs::write(
            dir.join("a.md"),
            "---\ntitle: A\ntags: []\nfolder: 工作/项目\npinned: true\n---\n\n旧正文",
        )
        .expect("写 A");

        // 未传 → 保留。
        let result = notes_save(
            vault.clone(),
            "a.md".into(),
            "A".into(),
            vec![],
            "新正文".into(),
            None,
            None,
            None,
        )
        .expect("应保存成功");
        let NoteSaveResult::Saved { meta } = result else {
            panic!("应正常保存");
        };
        assert_eq!(meta.folder, "工作/项目");
        assert!(meta.pinned);

        // 传入 → 覆盖（移动到另一文件夹 + 取消置顶）。
        let result = notes_save(
            vault,
            "a.md".into(),
            "A".into(),
            vec![],
            "再改".into(),
            None,
            Some("生活".into()),
            Some(false),
        )
        .expect("应保存成功");
        let NoteSaveResult::Saved { meta } = result else {
            panic!("应正常保存");
        };
        assert_eq!(meta.folder, "生活");
        assert!(!meta.pinned);
        let text = std::fs::read_to_string(dir.join("a.md")).expect("读回");
        assert!(text.contains("folder: 生活"));
        assert!(!text.contains("pinned: true"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B4：create 带 folder 写入 frontmatter；不带保持 B0 形态。
    #[test]
    fn 新建笔记带文件夹() {
        let dir = std::env::temp_dir().join("qx-notes-folder-create-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建库目录");
        let vault = dir.to_string_lossy().into_owned();
        let meta =
            notes_create(vault.clone(), "子笔记".into(), Some("工作/项目".into())).expect("应创建");
        assert_eq!(meta.folder, "工作/项目");
        assert!(!meta.pinned);
        let text = std::fs::read_to_string(dir.join(&meta.path)).expect("读回");
        assert!(text.contains("folder: 工作/项目"));

        let meta = notes_create(vault, "根笔记".into(), None).expect("应创建");
        assert_eq!(meta.folder, "");
        let text = std::fs::read_to_string(dir.join(&meta.path)).expect("读回");
        assert!(!text.contains("folder:"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
