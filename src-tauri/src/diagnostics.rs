//! 诊断域（B3 任务 4）：一页拿齐排障所需的最小事实——
//! 版本/commit、数据目录与日志路径、日志尾部、凭据加密状态。
//! 隧道/同步的实时状态由前端另调 server_status / sync_remote_status /
//! remote_status 拼进诊断报告（它们各有轮询通道，这里不重复实现）。

use std::path::Path;

use serde::Serialize;
use tauri::{AppHandle, State};

use crate::error::Result;
use crate::paths;

/// 日志尾部行数：够排障，不至于把 IPC 撑大。
const LOG_TAIL_LINES: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppDiagnostics {
    pub name: String,
    pub version: String,
    pub identifier: String,
    pub platform: String,
    /// 构建 commit（短 sha）；取不到为 "unknown"（见 git_commit）。
    pub commit: String,
    pub data_dir: String,
    pub log_path: String,
    pub log_tail: Vec<String>,
    /// 实例凭据是否已加密落盘（B3 任务 6 的可见性）。
    pub credential_encrypted: bool,
}

#[tauri::command]
pub fn app_diagnostics(
    app: AppHandle,
    state: State<'_, crate::AppState>,
) -> Result<AppDiagnostics> {
    let package = app.package_info();
    let data_dir = paths::data_dir(&app)?;
    let log_path = paths::log_path(&app)?;
    let settings = state
        .settings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok(AppDiagnostics {
        name: package.name.clone(),
        version: package.version.to_string(),
        identifier: app.config().identifier.clone(),
        platform: std::env::consts::OS.to_string(),
        commit: git_commit(),
        data_dir: data_dir.to_string_lossy().into_owned(),
        log_path: log_path.to_string_lossy().into_owned(),
        log_tail: read_log_tail(&log_path, LOG_TAIL_LINES),
        credential_encrypted: settings.server.instance_token_enc.is_some(),
    })
}

/// 构建 commit 的三级来源：
/// ① CI 注入的环境变量 QIANXUN_GIT_COMMIT（打包机钩子，预留）；
/// ② 源码目录的 .git/HEAD（开发机 debug 构建恒有——CARGO_MANIFEST_DIR
///    编译期指向 src-tauri，其父目录即仓库根）；
/// ③ 都取不到 → "unknown"（release 安装机无源码目录，属预期）。
fn git_commit() -> String {
    if let Some(commit) = option_env!("QIANXUN_GIT_COMMIT") {
        return short_sha(commit);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo) = manifest.parent() {
        if let Some(commit) = read_git_head(repo) {
            return short_sha(&commit);
        }
    }
    "unknown".to_string()
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// 读仓库 HEAD 指向的 commit sha：支持符号引用（loose ref → packed-refs
/// 兜底）与 detached HEAD。worktree 的 .git 文件形态不解析（返回 None）。
fn read_git_head(repo: &Path) -> Option<String> {
    let git_dir = repo.join(".git");
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    let sha = if let Some(reference) = head.strip_prefix("ref: ") {
        let loose = std::fs::read_to_string(git_dir.join(reference)).ok();
        match loose {
            Some(text) => text.trim().to_string(),
            None => packed_ref(&git_dir, reference)?,
        }
    } else {
        head.to_string()
    };
    // 形状护栏：40 位 hex（sha1）或 64 位（sha256），其余视为损坏。
    let valid = (sha.len() == 40 || sha.len() == 64) && sha.chars().all(|c| c.is_ascii_hexdigit());
    valid.then_some(sha)
}

/// packed-refs 行格式：`<sha> <ref>`（注释行以 # 或 ^ 开头）。
fn packed_ref(git_dir: &Path, reference: &str) -> Option<String> {
    let text = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(sha) = parts.next() else { continue };
        if parts.next() == Some(reference) {
            return Some(sha.to_string());
        }
    }
    None
}

/// 日志尾部：读失败（不存在/占用）返回空表——诊断页不因日志缺失而报错。
fn read_log_tail(path: &Path, n: usize) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    tail_lines(&String::from_utf8_lossy(&bytes), n)
}

fn tail_lines(text: &str, n: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 日志尾部_不足n行全给_超n行取尾() {
        assert!(tail_lines("", 100).is_empty());
        assert_eq!(tail_lines("a\nb", 100), vec!["a", "b"]);
        let text = (1..=150)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tail = tail_lines(&text, 100);
        assert_eq!(tail.len(), 100);
        assert_eq!(tail[0], "line 51");
        assert_eq!(tail[99], "line 150");
    }

    fn git_scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-diag-git-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        dir
    }

    #[test]
    fn git_head_loose引用() {
        let repo = git_scratch("loose");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(repo.join(".git/refs/heads")).unwrap();
        std::fs::write(repo.join(".git/refs/heads/main"), format!("{sha}\n")).unwrap();
        assert_eq!(read_git_head(&repo).as_deref(), Some(sha));
        assert_eq!(short_sha(sha), "0123456789ab");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn git_head_packed兜底与detached() {
        let repo = git_scratch("packed");
        let sha = "fedcba9876543210fedcba9876543210fedcba98";
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            repo.join(".git/packed-refs"),
            format!("# pack-refs with: peeled fully-peeled sorted\n{sha} refs/heads/main\n"),
        )
        .unwrap();
        assert_eq!(read_git_head(&repo).as_deref(), Some(sha));
        // detached：HEAD 直接是 sha。
        std::fs::write(repo.join(".git/HEAD"), format!("{sha}\n")).unwrap();
        assert_eq!(read_git_head(&repo).as_deref(), Some(sha));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn git_head_缺失或损坏返回none() {
        let repo = git_scratch("missing");
        assert!(read_git_head(&repo).is_none(), "无 HEAD 应 None");
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(
            read_git_head(&repo).is_none(),
            "loose 与 packed 都缺应 None"
        );
        std::fs::write(repo.join(".git/HEAD"), "not-a-sha\n").unwrap();
        assert!(read_git_head(&repo).is_none(), "形状不符应 None");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn 日志文件缺失返回空表() {
        let ghost = std::env::temp_dir().join("qx-diag-ghost.log");
        let _ = std::fs::remove_file(&ghost);
        assert!(read_log_tail(&ghost, 100).is_empty());
    }
}
