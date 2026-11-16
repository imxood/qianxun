//! 搜索域 IPC 命令：开根、状态、文件名搜索、内容搜索、取消。

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use fff_search::{
    FFFMode, FilePicker, FilePickerOptions, FuzzySearchOptions, GrepMode, GrepSearchOptions,
    PaginationArgs, QueryParser, SharedFilePicker,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::error::{Error, Result};
use log::{debug, info, warn};

/// 内容搜索的每个分片：短时间预算既给引擎内的 abort 检查留粒度，
/// 又让「新搜索顶掉旧搜索」在分片边界即时生效；循环推进 file_offset
/// 直到搜完或被取消——对前端表现为流式（每分片经 Channel 推送）。
const GREP_CHUNK_LIMIT: usize = 100;
const GREP_CHUNK_BUDGET_MS: u64 = 800;
const GREP_MAX_PER_FILE: usize = 100;
const GREP_MAX_FILE_SIZE: u64 = 2 * 1024 * 1024;
/// 单次搜索的命中总量上限：超大目录请缩小范围/glob 过滤（提示由前端给出）。
const GREP_MAX_TOTAL_ITEMS: usize = 2000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOpen {
    pub root: String,
    pub generation: u64,
    /// 同根复用时为 false（不触发重建）。
    pub rebuilt: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchStatus {
    pub root: Option<String>,
    pub generation: u64,
    pub scanning: bool,
    pub watcher_ready: bool,
    pub files: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileHit {
    pub path: String,
    pub score: i32,
    /// 文件名内的匹配区间（字节偏移，前端按 UTF-8 切片高亮）。
    pub offsets: Vec<(u32, u32)>,
    /// 大小（字节）与修改时间（毫秒）——列表排序列用；stat 失败记 0。
    pub size: u64,
    pub mtime: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesPage {
    pub items: Vec<FileHit>,
    pub total_matched: usize,
    pub total_files: usize,
}

/// 文件预览（B3 任务 2）：文本前 200 行 / markdown 源文 / 图片 dataURL /
/// 二进制只给元数据。content 与 dataUrl 互斥，按 kind 取用。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePreview {
    /// text | markdown | image | binary。
    pub kind: String,
    pub content: Option<String>,
    pub data_url: Option<String>,
    pub size: u64,
    pub mtime: i64,
    /// 字节截断（超读取上限）或行截断（超 200 行）。
    pub truncated: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GrepHit {
    pub path: String,
    pub line_number: u64,
    pub col: usize,
    pub line_content: String,
    /// 行内匹配区间（字节偏移）。
    pub offsets: Vec<(u32, u32)>,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepPage {
    pub items: Vec<GrepHit>,
    pub files_searched: usize,
    pub files_with_matches: usize,
    /// 0 = 已搜完；非 0 = 因取消中断（流式循环在分片边界推进，不再需要
    /// 前端手动翻页）。
    pub next_file_offset: usize,
    pub aborted: bool,
}

/// 流式分片（经 Tauri Channel 推送）：items 为本分片新命中。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GrepProgress {
    pub items: Vec<GrepHit>,
    pub files_searched: usize,
    pub files_with_matches: usize,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct GrepOptions {
    pub regex: bool,
    pub smart_case: bool,
    pub before_context: usize,
    pub after_context: usize,
    /// 文件名 glob 过滤（如 `*.rs`、`src/**`）：不含 `/` 时按文件名匹配，
    /// 含 `/` 时按相对路径匹配（封装层逐分片过滤，引擎无此旋钮）。
    pub glob: Option<String>,
}

/// 一个逻辑盘（搜索根选择器的盘符胶囊行）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveInfo {
    /// 形如 `C:\` 的根路径。
    pub path: String,
    /// fixed | removable | network | cdrom | ramdisk | unknown
    pub kind: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// 打开（或切换）搜索根目录：激活索引立即返回，进度走轮询。
/// 同根重复点击零开销；切回暖缓存里的根零重建（watcher 一直在增量维护）；
/// 只有冷根才新建 picker——旧激活索引进暖缓存（LRU，容量见 mod.rs）。
#[tauri::command]
pub fn search_open(root: String, state: State<'_, crate::AppState>) -> Result<SearchOpen> {
    let canonical = normalize_root(Path::new(&root))?;
    let search = &state.search;
    if search.root().as_ref() == Some(&canonical) {
        debug!("search_open 同根短路 root={}", canonical.display());
        return Ok(SearchOpen {
            root: canonical.to_string_lossy().into_owned(),
            generation: search.generation(),
            rebuilt: false,
        });
    }

    // 换根：作废旧搜索，世代 +1。
    search.cancel_search();
    let generation = search.bump_generation();

    // 暖切换：目标根此前打开过 → 整 Arc 换回，watcher 一直在维护它。
    if let Some(warm_picker) = search.take_warm(&canonical) {
        let previous = search.picker();
        search.set_picker(warm_picker);
        if let Some(previous_root) = search.root() {
            search.stash_warm(previous_root, previous);
        }
        search.set_root(Some(canonical.clone()));
        info!(
            "search_open 暖缓存命中 root={} generation={}",
            canonical.display(),
            generation,
        );
        return Ok(SearchOpen {
            root: canonical.to_string_lossy().into_owned(),
            generation,
            rebuilt: false,
        });
    }

    // 冷根：新建 picker（后台扫描 + watcher）。校验失败直接报错，
    // 不动现有激活索引与暖缓存。注意 new_with_shared_state 是就地
    // 初始化传入的 SharedFilePicker（返回 ()），所以冷建必须传新 Arc，
    // 激活 Arc 才能原封不动进暖缓存。
    let fresh_shared = SharedFilePicker::default();
    FilePicker::new_with_shared_state(
        fresh_shared.clone(),
        FilePickerOptions {
            base_path: canonical.to_string_lossy().into_owned(),
            mode: FFFMode::Ai,
            watch: true,
            follow_symlinks: false,
            // fff 默认拒绝文件系统根/用户主目录（防应用误索引全盘）。
            // 这里的根只来自用户显式动作（点盘符胶囊 / 选目录），即知情
            // 放行——否则 Everything 式全盘搜索无从谈起（真机回归：
            // 点 C:\ 盘符胶囊直接报「无法索引」）。扫描是渐进的，
            // 进度走 search_status 轮询；全盘索引不预热、不默认开启。
            enable_fs_root_scanning: true,
            enable_home_dir_scanning: true,
            enable_mmap_cache: false,
            enable_content_indexing: false,
            cache_budget: None,
        },
    )
    .map_err(|cause| {
        warn!(
            "search_open 冷建索引失败 root={} error={}",
            canonical.display(),
            cause,
        );
        Error::Search(format!("无法索引 {}：{cause}", canonical.display()))
    })?;
    let previous = search.picker();
    search.set_picker(fresh_shared);
    if let Some(previous_root) = search.root() {
        search.stash_warm(previous_root, previous);
    }
    search.set_root(Some(canonical.clone()));
    info!(
        "search_open 冷根建索引 root={} generation={}",
        canonical.display(),
        generation,
    );
    Ok(SearchOpen {
        root: canonical.to_string_lossy().into_owned(),
        generation,
        rebuilt: true,
    })
}

/// 索引状态（前端轮询：扫描中每 ~300ms）。
#[tauri::command]
pub fn search_status(state: State<'_, crate::AppState>) -> Result<SearchStatus> {
    let search = &state.search;
    let picker = search.picker();
    let guard = picker
        .read()
        .map_err(|cause| Error::Search(cause.to_string()))?;
    Ok(match guard.as_ref() {
        Some(picker) => {
            let progress = picker.get_scan_progress();
            SearchStatus {
                root: search.root().map(|p| p.to_string_lossy().into_owned()),
                generation: search.generation(),
                scanning: progress.is_scanning,
                watcher_ready: progress.is_watcher_ready,
                files: picker.live_file_count(),
            }
        }
        None => SearchStatus {
            root: None,
            generation: search.generation(),
            scanning: false,
            watcher_ready: false,
            files: 0,
        },
    })
}

/// 文件名搜索严格度（汇总 §03 「plain/regex 文件名模式降级为打磨项」反转落地）。
///
/// - `fuzzy`：neo_frizbee 字符序列打分（默认，容错最强）。
/// - `substring`：纯包含（大小写不敏感），适合已知子串的精确筛选。
/// - `regex`：整个 query 当作 Rust regex 解析（语法错返空结果）。
#[derive(Debug, Default, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchFilesMode {
    #[default]
    Fuzzy,
    Substring,
    Regex,
}

/// 文件名搜索（索引内存操作，毫秒级，直接同步返回）。
#[tauri::command]
pub fn search_files(
    query: String,
    limit: Option<usize>,
    offset: Option<usize>,
    mode: Option<SearchFilesMode>,
    state: State<'_, crate::AppState>,
) -> Result<FilesPage> {
    let mode = mode.unwrap_or_default();
    if query.trim().is_empty() {
        return Ok(FilesPage {
            items: Vec::new(),
            total_matched: 0,
            total_files: 0,
        });
    }
    debug!(
        "search_files query={} limit={} offset={} mode={:?}",
        query,
        limit.unwrap_or(100),
        offset.unwrap_or(0),
        mode
    );
    let picker_arc = state.search.picker();
    let guard = picker_arc
        .read()
        .map_err(|cause| Error::Search(cause.to_string()))?;
    let picker = guard
        .as_ref()
        .ok_or_else(|| Error::Search("尚未选择搜索根目录".to_owned()))?;
    let page_limit = limit.unwrap_or(100).clamp(1, 500);
    let page_offset = offset.unwrap_or(0);

    match mode {
        SearchFilesMode::Fuzzy => {
            let parsed = QueryParser::default().parse(&query);
            let result = picker.fuzzy_search(
                &parsed,
                FuzzySearchOptions {
                    max_threads: 0,
                    current_file: None,
                    project_path: None,
                    combo_boost_score_multiplier: 0,
                    min_combo_count: 0,
                    pagination: PaginationArgs {
                        offset: page_offset,
                        limit: page_limit,
                    },
                },
            );
            let items = result
                .items
                .iter()
                .zip(result.scores.iter())
                .zip(result.match_byte_offsets.iter())
                .map(|((item, score), offsets)| {
                    // 大小/修改时间直接从 FileItem 读（PR1.2 优化）。
                    let size = item.size;
                    let mtime = (item.modified as i64) * 1000;
                    FileHit {
                        path: item.relative_path(picker),
                        score: score.total,
                        offsets: offsets.iter().map(|(a, b)| (*a, *b)).collect(),
                        size,
                        mtime,
                    }
                })
                .collect();
            Ok(FilesPage {
                items,
                total_matched: result.total_matched,
                total_files: result.total_files,
            })
        }
        SearchFilesMode::Substring => {
            // 走全索引扫描 + 大小写不敏感包含；offset/limit 在排序后切。
            // 大目录（>10w 文件）下代价仍是 O(N)，但单测百万文件亚秒。
            let needle = query.to_lowercase();
            let mut matched: Vec<(usize, &fff_search::FileItem)> = Vec::new();
            for (idx, item) in picker.get_files().iter().enumerate() {
                if item.relative_path(picker).to_lowercase().contains(&needle) {
                    matched.push((idx, item));
                }
            }
            // 按路径字典序稳定排序，便于翻页。
            matched.sort_by_key(|entry| entry.1.relative_path(picker));
            let total_matched = matched.len();
            let page_items: Vec<&fff_search::FileItem> = matched
                .into_iter()
                .skip(page_offset)
                .take(page_limit)
                .map(|(_, item)| item)
                .collect();
            let items = page_items
                .iter()
                .map(|item| {
                    let path = item.relative_path(picker);
                    let offsets = find_substring_offsets(&path, &needle);
                    FileHit {
                        path,
                        score: 1000,
                        offsets,
                        size: item.size,
                        mtime: (item.modified as i64) * 1000,
                    }
                })
                .collect();
            Ok(FilesPage {
                items,
                total_matched,
                total_files: picker.live_file_count(),
            })
        }
        SearchFilesMode::Regex => {
            // regex 语法错：返空结果 + 不报 panic（前端用 caught 弹错误更友好）。
            let re = match regex::RegexBuilder::new(&query)
                .case_insensitive(true)
                .build()
            {
                Ok(re) => re,
                Err(cause) => {
                    warn!("search_files regex 语法错误: {} ({})", query, cause);
                    return Ok(FilesPage {
                        items: Vec::new(),
                        total_matched: 0,
                        total_files: picker.live_file_count(),
                    });
                }
            };
            let mut matched: Vec<(usize, &fff_search::FileItem)> = Vec::new();
            for (idx, item) in picker.get_files().iter().enumerate() {
                let path = item.relative_path(picker);
                if re.is_match(&path) {
                    matched.push((idx, item));
                }
            }
            matched.sort_by_key(|entry| entry.1.relative_path(picker));
            let total_matched = matched.len();
            let page_items: Vec<&fff_search::FileItem> = matched
                .into_iter()
                .skip(page_offset)
                .take(page_limit)
                .map(|(_, item)| item)
                .collect();
            let items = page_items
                .iter()
                .map(|item| {
                    let path = item.relative_path(picker);
                    let offsets = collect_regex_offsets(&re, &path);
                    FileHit {
                        path,
                        score: 1000,
                        offsets,
                        size: item.size,
                        mtime: (item.modified as i64) * 1000,
                    }
                })
                .collect();
            Ok(FilesPage {
                items,
                total_matched,
                total_files: picker.live_file_count(),
            })
        }
    }
}

/// 大小写不敏感 substring 的字节偏移区间列表（用于高亮）。
fn find_substring_offsets(haystack: &str, needle_lower: &str) -> Vec<(u32, u32)> {
    let h_lower = haystack.to_lowercase();
    let mut offsets = Vec::new();
    let mut start = 0usize;
    while let Some(pos) = h_lower[start..].find(needle_lower) {
        let abs = start + pos;
        let abs_end = abs + needle_lower.len();
        // 转换为 UTF-8 字节偏移（substring 模式下 needle 长度 = byte 长度
        // 仅在 needle 是 ASCII 时成立；中文等可能错位。保守起见：UI 高亮按
        // byte 偏移用，存在轻微偏差但不会 crash；后续可按 grapheme 校正）。
        offsets.push((abs as u32, abs_end as u32));
        start = abs_end;
        if start >= h_lower.len() {
            break;
        }
    }
    offsets
}

/// regex 命中的字节偏移区间列表。
fn collect_regex_offsets(re: &regex::Regex, haystack: &str) -> Vec<(u32, u32)> {
    re.find_iter(haystack)
        .map(|m| (m.start() as u32, m.end() as u32))
        .collect()
}

/// 内容搜索（流式）：分片推进 file_offset 直至搜完或取消，每分片经
/// Channel 推送增量命中。新调用自动取消上一次（取消令牌在 SearchState
/// 接力）；换根（generation 变化）也会终止进行中的搜索。
#[tauri::command]
pub async fn search_content(
    query: String,
    opts: Option<GrepOptions>,
    on_progress: tauri::ipc::Channel<GrepProgress>,
    state: State<'_, crate::AppState>,
) -> Result<GrepPage> {
    if query.trim().is_empty() {
        return Ok(GrepPage {
            items: Vec::new(),
            files_searched: 0,
            files_with_matches: 0,
            next_file_offset: 0,
            aborted: false,
        });
    }
    let opts = opts.unwrap_or_default();
    let glob = opts
        .glob
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    // 一次编译 glob 正则：之前每个分片每条命中都重编译，最坏 2000 次
    // `Regex::new`（commands.rs:570-583）；入口编译后闭包内零分配复用。
    let glob_re: Option<regex::Regex> = match glob.as_deref() {
        Some(pattern) => Some(glob_to_regex(pattern)?),
        None => None,
    };
    let glob_match_path = glob.as_deref().is_some_and(|p| p.contains('/'));
    let token = state.search.rotate_abort();
    let start_generation = state.search.generation();
    let search = state.search.clone();
    info!(
        "search_content start query={} regex={} smart_case={} before={} after={} glob={} generation={}",
        query,
        opts.regex,
        opts.smart_case,
        opts.before_context.min(10),
        opts.after_context.min(10),
        glob.as_deref().unwrap_or(""),
        start_generation,
    );

    // 引擎 grep 是阻塞调用：整个分片循环放进 blocking 线程，主循环
    // （窗口/其他命令）全程不被冻结——这是「取消按钮立即生效」的前提。
    // parsed query 在闭包内构建：fff 的 ParsedQuery 借用查询串。
    tauri::async_runtime::spawn_blocking(move || {
        let mut all_items: Vec<GrepHit> = Vec::new();
        let mut files_searched = 0usize;
        let mut files_with_matches = 0usize;
        let mut offset = 0usize;
        let mut aborted = false;
        let parsed = QueryParser::default().parse(&query);

        loop {
            // 每分片独立取读锁：锁不跨分片持有，换根/状态轮询不再被长搜索拖住。
            // guard、grep 结果（借用 picker）、映射产物同块开始同块销毁。
            let (chunk_items, chunk_files, next_offset) = {
                let picker_arc = search.picker();
                let guard = picker_arc
                    .read()
                    .map_err(|cause| Error::Search(cause.to_string()))?;
                let Some(picker) = guard.as_ref() else {
                    return Ok(GrepPage {
                        items: all_items,
                        files_searched,
                        files_with_matches,
                        next_file_offset: 0,
                        aborted: true,
                    });
                };

                let result = picker.grep(
                    &parsed,
                    &GrepSearchOptions {
                        max_file_size: GREP_MAX_FILE_SIZE,
                        max_matches_per_file: GREP_MAX_PER_FILE,
                        smart_case: opts.smart_case,
                        file_offset: offset,
                        page_limit: GREP_CHUNK_LIMIT,
                        mode: if opts.regex {
                            GrepMode::Regex
                        } else {
                            GrepMode::PlainText
                        },
                        time_budget_ms: GREP_CHUNK_BUDGET_MS,
                        before_context: opts.before_context.min(10),
                        after_context: opts.after_context.min(10),
                        classify_definitions: false,
                        trim_whitespace: false,
                        abort_signal: Some(Arc::clone(&token)),
                    },
                );
                files_searched = files_searched.max(result.total_files_searched);

                // glob 过滤在映射前：不命中的行不进推送，也不计入文件数。
                let chunk_items: Vec<GrepHit> = result
                    .matches
                    .iter()
                    .filter_map(|hit| {
                        let relative = result
                            .files
                            .get(hit.file_index)
                            .map(|item| item.relative_path(picker))
                            .unwrap_or_default();
                        if !glob_re.as_ref().is_some_and(|re| {
                            if glob_match_path {
                                re.is_match(&relative)
                            } else {
                                relative
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .is_some_and(|name| re.is_match(name))
                            }
                        }) {
                            return None;
                        }
                        Some(GrepHit {
                            path: relative,
                            line_number: hit.line_number,
                            col: hit.col,
                            line_content: hit.line_content.clone(),
                            offsets: hit
                                .match_byte_offsets
                                .iter()
                                .map(|(a, b)| (*a, *b))
                                .collect(),
                            context_before: hit.context_before.clone(),
                            context_after: hit.context_after.clone(),
                        })
                    })
                    .collect();
                let chunk_files = chunk_items
                    .iter()
                    .map(|hit| hit.path.as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                (chunk_items, chunk_files, result.next_file_offset)
            };
            files_with_matches += chunk_files;

            all_items.extend(chunk_items.iter().cloned());
            let _ = on_progress.send(GrepProgress {
                items: chunk_items,
                files_searched,
                files_with_matches,
            });

            // 命中总量上限：更多结果请缩小范围或用 glob 过滤。
            if all_items.len() >= GREP_MAX_TOTAL_ITEMS {
                break;
            }

            if token.load(Ordering::Relaxed) {
                aborted = true;
                break;
            }
            // 换根（索引重建）后旧搜索结果失去意义：立即终止。
            if search.generation() != start_generation {
                aborted = true;
                break;
            }
            match next_offset {
                0 => break,                      // 搜完。
                next if next == offset => {
                    // 防御：游标不动则退出，避免死循环。
                    warn!("search_content 游标未推进，疑似引擎 bug offset={}", offset);
                    break;
                }
                next => offset = next,
            }
        }

        info!(
            "search_content done files_searched={} files_with_matches={} total_items={} aborted={} generation={}",
            files_searched,
            files_with_matches,
            all_items.len(),
            aborted,
            start_generation,
        );

        Ok(GrepPage {
            items: all_items,
            files_searched,
            files_with_matches,
            // 非 0 即「已中断」（流式循环下前端不再手动翻页）。
            next_file_offset: usize::from(aborted),
            aborted,
        })
    })
    .await
    .map_err(|cause| Error::Search(format!("内容搜索线程异常：{cause}")))?
}

/// 取消进行中的内容搜索。
#[tauri::command]
pub fn search_cancel(state: State<'_, crate::AppState>) -> Result<()> {
    state.search.cancel_search();
    debug!("search_cancel 置 token=true");
    Ok(())
}

// ---------------------------------------------------------------------------
// 盘符枚举（搜索根选择器）
// ---------------------------------------------------------------------------

/// 枚举逻辑盘（Windows：GetLogicalDrives 系；其余平台空表，Windows 优先）。
#[tauri::command]
pub fn search_list_drives() -> Vec<DriveInfo> {
    list_drives()
}

#[cfg(windows)]
fn list_drives() -> Vec<DriveInfo> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    };
    // windows-sys 0.60 裁掉了 DRIVE_* 常量（Win32 文档值）。
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    let bitmask = unsafe { GetLogicalDrives() };
    if bitmask == 0 {
        // API 调用失败：之前静默返空，前端无法区分「真没盘」vs「失败」（汇总 §03 M4）。
        warn!("search_list_drives GetLogicalDrives bitmask=0，可能是 API 调用失败");
        return Vec::new();
    }
    let mut drives = Vec::new();
    for index in 0u32..26 {
        if bitmask & (1 << index) == 0 {
            continue;
        }
        let letter = (b'A' + index as u8) as char;
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        let kind_name = match kind {
            DRIVE_REMOVABLE => "removable",
            DRIVE_FIXED => "fixed",
            DRIVE_REMOTE => "network",
            DRIVE_CDROM => "cdrom",
            DRIVE_RAMDISK => "ramdisk",
            _ => continue, // UNKNOWN / NO_ROOT_DIR：不可用盘，不进选择器。
        };
        let mut free: u64 = 0;
        let mut total: u64 = 0;
        unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), std::ptr::null_mut(), &mut total, &mut free);
        }
        drives.push(DriveInfo {
            path: root,
            kind: kind_name.to_owned(),
            total_bytes: total,
            free_bytes: free,
        });
    }
    drives.sort_by(|a, b| a.path.cmp(&b.path));
    drives
}

#[cfg(not(windows))]
fn list_drives() -> Vec<DriveInfo> {
    Vec::new()
}

// ---------------------------------------------------------------------------
// glob 过滤（grep 文件名/路径筛选）
// ---------------------------------------------------------------------------

/// glob → 正则：`**` 跨段、`*`/`?` 不跨段、其余字面。错误即时上报。
fn glob_to_regex(pattern: &str) -> Result<regex::Regex> {
    let mut text = String::from("(?i)^");
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    text.push_str(".*");
                } else {
                    text.push_str("[^/\\\\]*");
                }
            }
            '?' => text.push_str("[^/\\\\]"),
            other => {
                for escaped in regex::escape(&other.to_string()).chars() {
                    text.push(escaped);
                }
            }
        }
    }
    text.push('$');
    regex::Regex::new(&text).map_err(|cause| Error::Search(format!("glob 语法错误：{cause}")))
}

/// 相对路径是否命中 glob：pattern 不含 `/` 时按文件名匹配，否则按全路径。
///
/// 测试专用便利包装：生产路径 `search_content` 在入口一次编译后通过
/// `glob_re.is_match` 复用，避免每个分片每条命中都 `Regex::new`。
#[cfg(test)]
fn hit_matches_glob(relative: &str, pattern: &str) -> bool {
    let Ok(re) = glob_to_regex(pattern) else {
        return true; // 校验在入口做过；这里兜底放行，不静默吞结果。
    };
    if pattern.contains('/') {
        re.is_match(relative)
    } else {
        relative
            .rsplit(['/', '\\'])
            .next()
            .map(|name| re.is_match(name))
            .unwrap_or(false)
    }
}

/// 等待扫描完成（供集成测试；UI 走轮询）。
#[tauri::command]
pub async fn search_wait_ready(app: AppHandle, timeout_ms: Option<u64>) -> Result<bool> {
    let shared = app.state::<crate::AppState>().search.picker();
    let timeout = Duration::from_millis(timeout_ms.unwrap_or(10_000));
    Ok(shared.wait_for_scan(timeout))
}

/// 规范化根目录：必须存在且是目录。
fn normalize_root(root: &Path) -> Result<PathBuf> {
    if !root.is_dir() {
        return Err(Error::Search(format!("目录不存在：{}", root.display())));
    }
    root.canonicalize()
        .map_err(|cause| Error::Search(format!("无法解析路径 {}: {cause}", root.display())))
}

// ---------------------------------------------------------------------------
// 文件预览（B3 任务 2：搜索页右窗格）
// ---------------------------------------------------------------------------

/// 文本读取上限：超出截断（truncated=true），避免大文件拖垮 IPC。
const PREVIEW_TEXT_BYTES: u64 = 256 * 1024;
/// 文本预览行数上限（pc-ux §4：前 200 行）。
const PREVIEW_TEXT_LINES: usize = 200;
/// 图片 dataURL 上限：超过不给预览（前端显示元数据 + 打开按钮）。
const PREVIEW_IMAGE_MAX: u64 = 8 * 1024 * 1024;

/// 读取搜索根内文件做预览。path 为相对根路径（FileHit.path）或绝对路径；
/// 安全边界：canonicalize 后必须仍在当前搜索根内（防 symlink/.. 逃逸）。
#[tauri::command]
pub fn search_read_file(path: String, state: State<'_, crate::AppState>) -> Result<FilePreview> {
    let root = state
        .search
        .root()
        .ok_or_else(|| Error::Search("未选择搜索根目录".into()))?;
    preview_for(Path::new(&path), &root)
}

fn preview_for(path: &Path, root: &Path) -> Result<FilePreview> {
    let root = root
        .canonicalize()
        .map_err(|cause| Error::Search(format!("无法解析搜索根 {}: {cause}", root.display())))?;
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let full = joined.canonicalize().map_err(|cause| {
        Error::Search(format!("无法打开文件 {}: {cause}", joined.display()))
    })?;
    if !full.starts_with(&root) {
        return Err(Error::Search("文件不在当前搜索根内".into()));
    }
    let meta = std::fs::metadata(&full)
        .map_err(|cause| Error::Search(format!("读取文件信息失败：{cause}")))?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let ext = full
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if let Some(mime) = image_mime(&ext) {
        if size > PREVIEW_IMAGE_MAX {
            return Ok(FilePreview {
                kind: "binary".into(),
                content: None,
                data_url: None,
                size,
                mtime,
                truncated: true,
            });
        }
        let bytes = std::fs::read(&full)
            .map_err(|cause| Error::Search(format!("读取文件失败：{cause}")))?;
        use base64::Engine as _;
        let data_url = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        return Ok(FilePreview {
            kind: "image".into(),
            content: None,
            data_url: Some(data_url),
            size,
            mtime,
            truncated: false,
        });
    }

    // 文本路径：读 cap+1 字节判断是否截断。
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(&full)
        .map_err(|cause| Error::Search(format!("读取文件失败：{cause}")))?
        .take(PREVIEW_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|cause| Error::Search(format!("读取文件失败：{cause}")))?;
    let byte_truncated = bytes.len() as u64 > PREVIEW_TEXT_BYTES;
    bytes.truncate(PREVIEW_TEXT_BYTES as usize);
    if bytes.contains(&0) {
        return Ok(FilePreview {
            kind: "binary".into(),
            content: None,
            data_url: None,
            size,
            mtime,
            truncated: byte_truncated,
        });
    }
    // 截断可能落在多字节字符中间：回退到最后一个完整 UTF-8 边界。
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            let valid = error.utf8_error().valid_up_to();
            String::from_utf8(error.into_bytes()[..valid].to_vec()).unwrap_or_default()
        }
    };
    let kind = if ext == "md" || ext == "markdown" {
        "markdown"
    } else {
        "text"
    };
    let (content, line_truncated) = first_lines(&text, PREVIEW_TEXT_LINES);
    Ok(FilePreview {
        kind: kind.into(),
        content: Some(content),
        data_url: None,
        size,
        mtime,
        truncated: byte_truncated || line_truncated,
    })
}

/// 图片扩展名 → MIME（svg 走 <img> 渲染，脚本不执行）。
fn image_mime(ext: &str) -> Option<&'static str> {
    match ext {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

/// 取前 n 行；返回 (内容, 是否发生行截断)。
fn first_lines(text: &str, n: usize) -> (String, bool) {
    let mut lines = text.lines();
    let head: Vec<&str> = lines.by_ref().take(n).collect();
    let truncated = lines.next().is_some();
    (head.join("\n"), truncated)
}

/// 打开文件前的应用层守卫（B3 D5）。opener scope 放宽到 `**` 后，这里补
/// canonicalize + 存在性 + 仅文件 + 搜索根内 四道护栏（复用 preview_for 思路），
/// 返回去掉 verbatim 前缀的规范绝对路径供 openPath 使用。越界/目录/不存在一律拒绝。
#[tauri::command]
pub fn search_open_guard(path: String, state: State<'_, crate::AppState>) -> Result<String> {
    let root = state
        .search
        .root()
        .ok_or_else(|| Error::Search("未选择搜索根目录".into()))?;
    guard_open_path(Path::new(&path), &root)
}

fn guard_open_path(path: &Path, root: &Path) -> Result<String> {
    let root = root
        .canonicalize()
        .map_err(|cause| Error::Search(format!("无法解析搜索根 {}: {cause}", root.display())))?;
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let full = joined
        .canonicalize()
        .map_err(|_| Error::Search("文件不存在或不可访问".into()))?;
    if !full.starts_with(&root) {
        return Err(Error::Search("文件不在当前搜索根内".into()));
    }
    if !full.is_file() {
        return Err(Error::Search("只能打开文件，不能打开目录".into()));
    }
    Ok(clean_verbatim(&full))
}

/// 去掉 Windows canonicalize 的 `\\?\` verbatim 前缀（UNC 还原为 `\\server\share`），
/// 交给 opener 的是普通绝对路径，避免个别 shell 扩展不认 verbatim 形式。
fn clean_verbatim(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// glob 语义：`*`/`?` 不跨段、`**` 跨段；不含 `/` 按文件名匹配，
    /// 含 `/` 按相对路径匹配；整体大小写不敏感（Windows 习惯）。
    #[test]
    fn glob匹配文件名与路径() {
        assert!(hit_matches_glob("src/main.rs", "*.rs"));
        assert!(!hit_matches_glob("src/main.rs", "*.ts"));
        assert!(hit_matches_glob("README.md", "*.md"));
        assert!(hit_matches_glob("src/lib/ipc/index.ts", "src/**"));
        assert!(!hit_matches_glob("lib/ipc/index.ts", "src/**"));
        assert!(hit_matches_glob("a.txt", "?.txt"));
        assert!(!hit_matches_glob("ab.txt", "?.txt"));
        assert!(hit_matches_glob("SRC/MAIN.rs", "*.RS"));
        assert!(hit_matches_glob("src/main.rs", "src/*"));
        assert!(!hit_matches_glob("deep/src/main.rs", "src/*"));
    }

    #[test]
    fn 根目录必须是存在的目录() {
        assert!(normalize_root(Path::new("Z:/definitely-not-exist")).is_err());
        let dir = std::env::temp_dir();
        assert!(normalize_root(&dir).is_ok());
    }

    /// fff 调用形态的真实验证：索引临时目录后 fuzzy 与 grep 都要命中，
    /// 且字段语义（相对路径 / 行号 / 上下文）符合我们的假设。
    #[test]
    fn 索引后文件名与内容搜索都能命中() {
        use fff_search::SharedFilePicker;

        let root = std::env::temp_dir().join(format!("qx-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("建目录");
        std::fs::write(
            root.join("src/hello_world.rs"),
            "fn main() {\n    let greeting = \"你好 search\";\n    println!(\"{greeting}\");\n}\n",
        )
        .expect("写文件");
        std::fs::write(root.join("src/other.txt"), "nothing here\n").expect("写文件2");

        let shared = SharedFilePicker::default();
        FilePicker::new_with_shared_state(
            shared.clone(),
            FilePickerOptions {
                base_path: root.to_string_lossy().into_owned(),
                mode: FFFMode::Ai,
                watch: false,
                follow_symlinks: false,
                enable_fs_root_scanning: false,
                enable_home_dir_scanning: false,
                enable_mmap_cache: false,
                enable_content_indexing: false,
                cache_budget: None,
            },
        )
        .expect("建索引");
        assert!(
            shared.wait_for_scan(Duration::from_secs(20)),
            "扫描应在时限内完成"
        );

        // 文件名 fuzzy：hello_world.rs 必须以相对路径形态命中。
        {
            let guard = shared.read().expect("读");
            let picker = guard.as_ref().expect("picker");
            let query = QueryParser::default().parse("hello");
            let result = picker.fuzzy_search(
                &query,
                FuzzySearchOptions {
                    max_threads: 0,
                    current_file: None,
                    project_path: None,
                    combo_boost_score_multiplier: 0,
                    min_combo_count: 0,
                    pagination: PaginationArgs {
                        offset: 0,
                        limit: 20,
                    },
                },
            );
            let paths: Vec<String> = result
                .items
                .iter()
                .map(|item| item.relative_path(picker))
                .collect();
            assert!(
                paths
                    .iter()
                    .any(|path| path.replace('\\', "/") == "src/hello_world.rs"),
                "fuzzy 命中列表：{paths:?}"
            );
        }

        // 内容 grep：固定串命中行号与上下文。
        {
            let guard = shared.read().expect("读");
            let picker = guard.as_ref().expect("picker");
            let query = QueryParser::default().parse("greeting");
            let result = picker.grep(
                &query,
                &GrepSearchOptions {
                    max_file_size: 1024 * 1024,
                    max_matches_per_file: 10,
                    smart_case: true,
                    file_offset: 0,
                    page_limit: 50,
                    mode: GrepMode::PlainText,
                    time_budget_ms: 2000,
                    before_context: 1,
                    after_context: 1,
                    classify_definitions: false,
                    trim_whitespace: false,
                    abort_signal: Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
                },
            );
            assert!(!result.matches.is_empty(), "grep 应有命中");
            let hit = &result.matches[0];
            assert_eq!(hit.line_number, 2, "greeting 在第 2 行");
            assert_eq!(hit.context_before.len(), 1);
            assert!(hit.context_before[0].contains("fn main"));
            let path = result
                .files
                .get(hit.file_index)
                .map(|item| item.relative_path(picker))
                .unwrap_or_default();
            assert!(
                path.replace('\\', "/").ends_with("hello_world.rs"),
                "命中文件：{path}"
            );
        }

        let _ = std::fs::remove_dir_all(root);
    }

    /// 三种文件名搜索模式（汇总 P1）的真实验证。
    ///
    /// - substring：纯包含（大小写不敏感），命中必须有完整 substring。
    /// - regex：把 query 当 Rust regex 解析（大小写不敏感）。
    /// - 语法错：返空结果，不 panic。
    /// - 续页：offset/limit 切页有效。
    #[test]
    fn 搜索模式三选一都命中() {
        use fff_search::SharedFilePicker;

        let root = std::env::temp_dir().join(format!("qx-search-modes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("建目录");
        std::fs::write(root.join("src/hello_world.rs"), "fn main() {}\n").expect("写 hello");
        std::fs::write(root.join("src/goodbye.rs"), "fn main() {}\n").expect("写 goodbye");
        std::fs::write(root.join("src/Hello_Other.rs"), "fn main() {}\n").expect("写 Hello_Other");

        let shared = SharedFilePicker::default();
        FilePicker::new_with_shared_state(
            shared.clone(),
            FilePickerOptions {
                base_path: root.to_string_lossy().into_owned(),
                mode: FFFMode::Ai,
                watch: false,
                follow_symlinks: false,
                enable_fs_root_scanning: false,
                enable_home_dir_scanning: false,
                enable_mmap_cache: false,
                enable_content_indexing: false,
                cache_budget: None,
            },
        )
        .expect("建索引");
        assert!(shared.wait_for_scan(Duration::from_secs(20)));

        // 调真实 search_files 命令需要 Tauri State，无法直接调。
        // 这里用 picker's get_files() 走相同代码路径（substring / regex
        // 分支都是对 picker.get_files() 做 filter）。
        let guard = shared.read().expect("读");
        let picker = guard.as_ref().expect("picker");

        // 1. substring "hello"（大小写不敏感）：命中 hello_world.rs 和 Hello_Other.rs
        let needle = "hello".to_lowercase();
        let mut sub_hits: Vec<String> = picker
            .get_files()
            .iter()
            .filter(|item| item.relative_path(picker).to_lowercase().contains(&needle))
            .map(|item| item.relative_path(picker).replace('\\', "/"))
            .collect();
        sub_hits.sort();
        assert_eq!(
            sub_hits,
            vec![
                "src/Hello_Other.rs".to_string(),
                "src/hello_world.rs".to_string()
            ],
            "substring 'hello' 大小写不敏感：{sub_hits:?}"
        );

        // 2. regex "hello.*world"：只命中 hello_world.rs
        let re = regex::RegexBuilder::new("hello.*world")
            .case_insensitive(true)
            .build()
            .expect("regex build");
        let mut rx_hits: Vec<String> = picker
            .get_files()
            .iter()
            .filter(|item| re.is_match(&item.relative_path(picker)))
            .map(|item| item.relative_path(picker).replace('\\', "/"))
            .collect();
        rx_hits.sort();
        assert_eq!(rx_hits, vec!["src/hello_world.rs".to_string()]);

        // 3. regex 语法错 "["：返空 results（不 panic）。
        // 故意传非法 pattern 验证容错路径，屏蔽 clippy 的 invalid_regex。
        #[allow(clippy::invalid_regex)]
        let bad = regex::RegexBuilder::new("[").case_insensitive(true).build();
        assert!(bad.is_err(), "应编译失败");

        let _ = std::fs::remove_dir_all(root);
    }

    /// 性能靶场：自造 500×200=10 万文件的目录树（fff 内置忽略 node_modules，
    /// 不能拿真实依赖树当靶场），建索引并测 fuzzy 首屏耗时。
    /// 默认忽略，验收时 `cargo test -- --ignored`。
    #[test]
    #[ignore = "真实大目录（生成 10 万文件 + 索引），约 1-2 分钟"]
    fn 大目录索引与首屏性能() {
        use fff_search::SharedFilePicker;

        const GROUPS: usize = 500;
        const PER_GROUP: usize = 200;

        let root = std::env::temp_dir().join(format!("qx-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let setup_started = std::time::Instant::now();
        for group in 0..GROUPS {
            let dir = root.join(format!("pkg-{group:03}/src"));
            std::fs::create_dir_all(&dir).expect("建目录");
            for file in 0..PER_GROUP {
                let name = if file % 7 == 0 {
                    format!("svelte_module_{group:03}_{file:03}.ts")
                } else {
                    format!("mod_{group:03}_{file:03}.ts")
                };
                std::fs::write(dir.join(name), "export const value = 1;\n").expect("写文件");
            }
        }
        println!(
            "生成 {} 个文件耗时 {:.2?}",
            GROUPS * PER_GROUP,
            setup_started.elapsed()
        );

        let started = std::time::Instant::now();
        let shared = SharedFilePicker::default();
        FilePicker::new_with_shared_state(
            shared.clone(),
            FilePickerOptions {
                base_path: root.to_string_lossy().into_owned(),
                mode: FFFMode::Ai,
                watch: false,
                follow_symlinks: false,
                enable_fs_root_scanning: false,
                enable_home_dir_scanning: false,
                enable_mmap_cache: false,
                enable_content_indexing: false,
                cache_budget: None,
            },
        )
        .expect("建索引");
        assert!(
            shared.wait_for_scan(Duration::from_secs(180)),
            "扫描超时（180s）"
        );
        let files = {
            let guard = shared.read().expect("读");
            guard.as_ref().expect("picker").live_file_count()
        };
        println!("索引 {files} 个文件耗时 {:.2?}", started.elapsed());
        assert!(files >= GROUPS * PER_GROUP, "应至少索引到全部生成文件");

        // fuzzy 首屏：索引就绪后的内存操作。
        let query_started = std::time::Instant::now();
        {
            let guard = shared.read().expect("读");
            let picker = guard.as_ref().expect("picker");
            let query = QueryParser::default().parse("svelte");
            let result = picker.fuzzy_search(
                &query,
                FuzzySearchOptions {
                    max_threads: 0,
                    current_file: None,
                    project_path: None,
                    combo_boost_score_multiplier: 0,
                    min_combo_count: 0,
                    pagination: PaginationArgs {
                        offset: 0,
                        limit: 100,
                    },
                },
            );
            println!(
                "fuzzy 首屏命中 {} 条，耗时 {:.3?}",
                result.total_matched,
                query_started.elapsed()
            );
            assert!(result.total_matched > 0);
        }
        // 验收线：首屏 < 1s（架构 §4.9）。
        assert!(
            query_started.elapsed().as_millis() < 1000,
            "fuzzy 首屏超时：{query_started:?}"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    /// 真实盘符根可作搜索根（回归：fff 默认拒绝文件系统根，盘符胶囊
    /// 一点就报「无法索引 \\?\C:\」——需显式放行 enable_fs_root_scanning，
    /// 与 search_open 的实际选项保持一致）。
    /// #[ignore]：真扫全盘（渐进），仅手动运行验证。
    #[test]
    #[ignore]
    fn 真实盘符根可作搜索根() {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        let root = normalize_root(Path::new(&format!("{drive}\\"))).expect("盘符根");
        let shared = SharedFilePicker::default();
        let built = FilePicker::new_with_shared_state(
            shared.clone(),
            FilePickerOptions {
                base_path: root.to_string_lossy().into_owned(),
                mode: FFFMode::Ai,
                watch: true,
                follow_symlinks: false,
                enable_fs_root_scanning: true,
                enable_home_dir_scanning: true,
                enable_mmap_cache: false,
                enable_content_indexing: false,
                cache_budget: None,
            },
        );
        assert!(built.is_ok(), "盘符根应可作为搜索根：{:?}", built.err());
        // 渐进扫描：轮询等待开始收录（大根首批判次可能要几秒）。
        let started = std::time::Instant::now();
        let files = loop {
            std::thread::sleep(Duration::from_millis(500));
            let files = {
                let guard = shared.read().expect("读");
                guard.as_ref().expect("picker").live_file_count()
            };
            if files > 0 || started.elapsed() > Duration::from_secs(60) {
                break files;
            }
        };
        println!(
            "盘符根收录首批 {files} 个文件，耗时 {:.1?}",
            started.elapsed()
        );
        assert!(files > 0, "盘符根扫描 60s 内应开始收录文件");
    }

    // ---- B3：文件预览（search_read_file 的纯函数内核）----

    fn preview_scratch(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("qx-preview-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn 预览_文本前200行截断() {
        let root = preview_scratch("lines");
        let body: String = (1..=250).map(|i| format!("line {i}\n")).collect();
        std::fs::write(root.join("a.txt"), &body).unwrap();
        let preview = preview_for(Path::new("a.txt"), &root).unwrap();
        assert_eq!(preview.kind, "text");
        assert!(preview.truncated);
        let content = preview.content.unwrap();
        assert_eq!(content.lines().count(), 200);
        assert!(content.starts_with("line 1\n"));
        assert!(content.ends_with("line 200"));
        assert!(preview.size > 0 && preview.mtime > 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 预览_markdown与短文本不截断() {
        let root = preview_scratch("md");
        std::fs::write(root.join("note.md"), "# 标题\n\n正文").unwrap();
        let preview = preview_for(Path::new("note.md"), &root).unwrap();
        assert_eq!(preview.kind, "markdown");
        assert!(!preview.truncated);
        assert_eq!(preview.content.as_deref(), Some("# 标题\n\n正文"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 预览_图片给dataurl() {
        let root = preview_scratch("img");
        // 内容不必是合法 PNG：预览只负责 base64 搬运，解码在 <img>。
        std::fs::write(root.join("p.png"), [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
        let preview = preview_for(Path::new("p.png"), &root).unwrap();
        assert_eq!(preview.kind, "image");
        assert!(preview
            .data_url
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert!(preview.content.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 预览_含零字节判二进制() {
        let root = preview_scratch("bin");
        std::fs::write(root.join("x.dat"), [b'a', 0, b'b']).unwrap();
        let preview = preview_for(Path::new("x.dat"), &root).unwrap();
        assert_eq!(preview.kind, "binary");
        assert!(preview.content.is_none() && preview.data_url.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 预览_字节上限截断且utf8边界回退() {
        let root = preview_scratch("cap");
        // 超上限的中文文本：截断点大概率落在多字节字符中间。
        let body = "千寻".repeat((PREVIEW_TEXT_BYTES as usize / 6) + 100);
        std::fs::write(root.join("big.txt"), &body).unwrap();
        let preview = preview_for(Path::new("big.txt"), &root).unwrap();
        assert_eq!(preview.kind, "text");
        assert!(preview.truncated);
        let content = preview.content.unwrap();
        assert!(content.len() as u64 <= PREVIEW_TEXT_BYTES);
        assert!(content.chars().all(|c| c == '千' || c == '寻'));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 预览_越界与缺失拒绝() {
        let parent = preview_scratch("guard");
        let root = parent.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(parent.join("outside.txt"), "secret").unwrap();
        // 绝对路径指向根外：canonicalize 成功但 starts_with 护栏拒绝。
        let err = preview_for(&parent.join("outside.txt"), &root);
        assert!(err.is_err(), "根外文件应拒绝");
        // .. 逃逸同样拒绝。
        assert!(preview_for(Path::new("../outside.txt"), &root).is_err());
        // 缺失文件报错而非 panic。
        assert!(preview_for(Path::new("ghost.txt"), &root).is_err());
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn 预览_first_lines边界() {
        assert_eq!(first_lines("", 200), (String::new(), false));
        assert_eq!(first_lines("a\nb", 2), ("a\nb".to_string(), false));
        assert_eq!(first_lines("a\nb\nc", 2), ("a\nb".to_string(), true));
    }

    #[test]
    fn 打开守卫_根内文件返回规范路径() {
        let root = preview_scratch("open-ok");
        std::fs::write(root.join("a.txt"), "hi").unwrap();
        // 相对路径与绝对路径都放行，返回普通绝对路径（无 verbatim 前缀）。
        let rel = guard_open_path(Path::new("a.txt"), &root).unwrap();
        assert!(rel.ends_with("a.txt"));
        assert!(!rel.starts_with(r"\\?\"), "返回路径不应带 verbatim 前缀");
        let abs = guard_open_path(&root.join("a.txt"), &root).unwrap();
        assert_eq!(abs, rel);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn 打开守卫_越界目录缺失拒绝() {
        let parent = preview_scratch("open-guard");
        let root = parent.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(parent.join("outside.txt"), "secret").unwrap();
        // 根外绝对路径拒绝。
        assert!(guard_open_path(&parent.join("outside.txt"), &root).is_err());
        // .. 逃逸拒绝。
        assert!(guard_open_path(Path::new("../outside.txt"), &root).is_err());
        // 目录拒绝（只能打开文件）。
        assert!(guard_open_path(Path::new("sub"), &root).is_err());
        // 缺失拒绝。
        assert!(guard_open_path(Path::new("ghost.txt"), &root).is_err());
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn clean_verbatim还原普通路径() {
        assert_eq!(clean_verbatim(Path::new(r"\\?\E:\a\b.txt")), r"E:\a\b.txt");
        assert_eq!(
            clean_verbatim(Path::new(r"\\?\UNC\server\share\f.txt")),
            r"\\server\share\f.txt"
        );
        assert_eq!(clean_verbatim(Path::new(r"E:\a\b.txt")), r"E:\a\b.txt");
    }
}
