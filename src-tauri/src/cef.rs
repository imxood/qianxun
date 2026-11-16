//! Linux 路线的 runtime 装配：CEF（内嵌 Chromium）。
//!
//! Windows 走 `tauri-runtime-wry`（系统 WebView2），Linux 走
//! `tauri-runtime-cef`（CEF 154.x 自带 Chromium 内核）。两者的依赖在
//! Cargo.toml 里按 target 拆开，互不同时链接——tauri 只绑定一套 GTK，
//! 而 wry 路线要拖 WebKitGTK，CEF 路线走 GTK4。
//!
//! 远程调试（CDP）：CEF 不读 wry 那套 `additionalBrowserArgs`，端口要在
//! runtime 初始化参数里给。默认只在 debug 构建开，且端口可用
//! `QIANXUN_CDP_PORT` 覆盖；release 构建默认不开（远程调试端口对全机
//! 可达且无认证，属于安全暴露面）。

use tauri_runtime_cef::{Cef, RemoteDebugging};

/// 远程调试端口环境变量。
pub const CDP_PORT_ENV: &str = "QIANXUN_CDP_PORT";

/// 允许接入调试端口的额外来源环境变量（逗号分隔）。
pub const CDP_ORIGINS_ENV: &str = "QIANXUN_CDP_ORIGINS";

/// debug 构建的默认 CDP 端口（与 Windows 侧 tauri.debug.conf.json 的
/// `--remote-debugging-port=10222` 保持同一套口径，便于两平台用同一
/// 套探针脚本）。
pub const DEFAULT_CDP_PORT: u16 = 10222;

/// 额外放行的 WebSocket 来源。Chromium 默认接受无 Origin 头的客户端
/// （Playwright 的 connectOverCDP 就是这种），这里只在显式配置时追加，
/// 避免用 `--remote-allow-origins` 覆盖掉默认放行规则。
fn allowed_origins() -> Vec<String> {
    std::env::var(CDP_ORIGINS_ENV)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
        .map(str::to_string)
        .collect()
}

/// 追加 Chromium 命令行开关的环境变量（逗号或空格分隔）。
///
/// 用途：CEF/Chromium 在 Linux 上的行为（输入法、弹窗、缩放…）有大量
/// 开关可调，但 tauri-runtime-cef 尚未提供逐项配置。留这个口子后，遇到
/// 「改开关才能修」的问题时，用户可以只改环境变量重启验证，不必重新
/// 编译整个应用。
///
/// 例：`QIANXUN_CEF_ARGS=--disable-gtk-ime,--force-device-scale-factor=1`
///
/// 只接受以 `--` 开头的项，避免误把普通参数塞进 Chromium 命令行。
pub const EXTRA_ARGS_ENV: &str = "QIANXUN_CEF_ARGS";

/// 解析追加开关：逗号或空白分隔，忽略非 `--` 开头的项。
fn extra_args() -> Vec<String> {
    parse_extra_args(&std::env::var(EXTRA_ARGS_ENV).unwrap_or_default())
}

/// 纯函数：把环境变量里的原始文本解析成 Chromium 开关列表。
fn parse_extra_args(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|arg| arg.starts_with("--"))
        .map(str::to_string)
        .collect()
}

/// 解析远程调试端口：环境变量优先，其次 debug 构建用默认端口。
/// 端口必须在 1024-65535 之间（CEF 对范围外的值会忽略并告警）。
fn cdp_port() -> Option<u16> {
    let raw = match std::env::var(CDP_PORT_ENV) {
        Ok(value) => Some(value),
        Err(_) => {
            if cfg!(debug_assertions) {
                Some(DEFAULT_CDP_PORT.to_string())
            } else {
                None
            }
        }
    };
    let raw = raw?;
    let port = raw.trim().parse::<u16>().ok()?;
    if (1024..=65535).contains(&port) {
        Some(port)
    } else {
        None
    }
}

/// 装配 CEF runtime。
pub fn linux_cef_runtime() -> Cef {
    let mut cef = Cef::default();
    if let Some(port) = cdp_port() {
        cef = cef.remote_debugging(RemoteDebugging::Port {
            port,
            allowed_origins: allowed_origins(),
        });
    }
    for arg in extra_args() {
        cef = cef.command_line_arg(arg, None::<String>);
    }
    cef
}

/// 销毁 Chromium `base::MessagePumpGlib` 挂在默认 GLib 上下文上的 work source，
/// 返回销毁数量。**tauri-apps/tauri#16189 的应用侧 workaround**。
///
/// 根因（上游 issue 已实锤，本机 gdb 栈一致）：CEF 的 `MessagePumpExternal`
/// 继承 `MessagePumpGlib`，但 external_message_pump 模式下 `Run` 从不执行，
/// `state_` 恒为 null；基类构造器仍把 work source 挂到
/// `g_main_context_default()`（优先级 `G_PRIORITY_DEFAULT_IDLE`），其
/// `HandlePrepare` 在 `state_` 为 null 时每次都要求 0 超时、`HandleCheck`
/// 恒假——于是 winit-gtk4 泵循环里每个阻塞式 `g_main_context_iteration(TRUE)`
/// 都立即返回，主线程空转吃满 1 核。CEF 的调度实际全部走 runtime 自己的
/// pump GSource（`OnScheduleMessagePumpWork`），这个 work source 无事可做，
/// 销毁安全；`MessagePumpGlib` 析构时会再 destroy 一次，GLib 视为 no-op。
///
/// 识别条件（与上游补丁一致，三条同时满足才动手，避免误杀）：
/// 1. `prepare` 函数指针落在 libcef.so 的映射区间内（X11 源也在 libcef，
///    但优先级不是 IDLE；runtime 自己的 pump 不在 libcef）；
/// 2. 优先级 == `G_PRIORITY_DEFAULT_IDLE`；
/// 3. 只 poll 单个 fd，且该 fd 是 pipe（wakeup 管道；X11 源 poll 的是 socket）。
///
/// 必须在拥有默认 GLib 上下文的线程（主线程）、`cef::initialize` 之后调用
/// ——Tauri `setup` 钩子满足两者（上游 issue 评论确认 setup 时机有效）。
///
/// 不依赖 libc/cef crate：libcef 地址区间读 `/proc/self/maps`，pipe 判定读
/// `/proc/self/fd/<fd>` 符号链接（Linux 专用，本模块整体 cfg(linux)）。
///
/// **移除条件**：上游 tauri-runtime-cef 发布含 #16189 修复的版本后，升级并
/// 删除本函数与 setup 里的调用（届时本函数会找不到目标并告警，属预期）。
pub fn destroy_chromium_work_source() -> usize {
    use glib::ffi;

    let Some((cef_lo, cef_hi)) = cef_module_range() else {
        return 0;
    };

    unsafe {
        let context = ffi::g_main_context_default();
        // source id 顺序分配：挂一个探针拿到当前最大 id，作为枚举上界。
        let probe = ffi::g_idle_source_new();
        let upper = ffi::g_source_attach(probe, context);
        ffi::g_source_destroy(probe);
        ffi::g_source_unref(probe);

        let mut destroyed = 0;
        for id in 1..upper {
            let source = ffi::g_main_context_find_source_by_id(context, id);
            if source.is_null() || (*source).source_funcs.is_null() {
                continue;
            }
            let Some(prepare) = (*(*source).source_funcs).prepare else {
                continue;
            };
            let prepare_addr = prepare as usize;
            if !(cef_lo..cef_hi).contains(&prepare_addr)
                || ffi::g_source_get_priority(source) != ffi::G_PRIORITY_DEFAULT_IDLE
            {
                continue;
            }
            let poll_fds = (*source).poll_fds;
            if poll_fds.is_null() || !(*poll_fds).next.is_null() {
                continue;
            }
            let fd = (*((*poll_fds).data as *const ffi::GPollFD)).fd;
            if !fd_is_pipe(fd) {
                continue;
            }
            ffi::g_source_destroy(source);
            destroyed += 1;
        }
        destroyed
    }
}

/// libcef.so 在 `/proc/self/maps` 中的映射区间 [最低起址, 最高止址)。
fn cef_module_range() -> Option<(usize, usize)> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let mut lo = usize::MAX;
    let mut hi = 0usize;
    for line in maps.lines() {
        if !line.contains("libcef.so") {
            continue;
        }
        let range = line.split_whitespace().next()?;
        let (a, b) = range.split_once('-')?;
        let start = usize::from_str_radix(a, 16).ok()?;
        let end = usize::from_str_radix(b, 16).ok()?;
        lo = lo.min(start);
        hi = hi.max(end);
    }
    (lo < hi).then_some((lo, hi))
}

/// fd 是否为管道：读 `/proc/self/fd/<fd>` 链接目标（形如 `pipe:[12345]`）。
fn fd_is_pipe(fd: i32) -> bool {
    std::fs::read_link(format!("/proc/self/fd/{fd}"))
        .map(|target| target.to_string_lossy().starts_with("pipe:"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::parse_extra_args;

    #[test]
    fn 追加开关只认横线开头的项() {
        assert_eq!(
            parse_extra_args("--disable-gtk-ime, --force-device-scale-factor=1"),
            vec![
                "--disable-gtk-ime".to_string(),
                "--force-device-scale-factor=1".to_string()
            ]
        );
    }

    #[test]
    fn 追加开关忽略非开关文本与空串() {
        assert!(parse_extra_args("").is_empty());
        assert!(parse_extra_args("   ").is_empty());
        assert!(parse_extra_args("not-a-switch").is_empty());
        assert!(parse_extra_args("--keep,drop-me").eq(&vec!["--keep".to_string()]));
    }

    #[test]
    fn 追加开关支持空格分隔() {
        assert_eq!(
            parse_extra_args("--a --b\t--c"),
            vec!["--a".to_string(), "--b".to_string(), "--c".to_string()]
        );
    }
}
