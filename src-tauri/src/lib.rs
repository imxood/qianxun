//! 千寻 —— 个人开发者的工作台：管理 DSH、承载工具、连接远程。
//!
//! 装配：设置系统、窗口记忆、托盘、单实例，DSH 的检测/安装/supervisor
//! 托管与事件转发，以及搜索域（fff-search 索引 + 文件名/内容搜索）。

mod atomic;
mod backup;
mod bridge;
// Linux 路线的 runtime 装配（CEF 内嵌 Chromium）。Windows 走 wry。
#[cfg(target_os = "linux")]
mod cef;
mod child_output;
mod cred;
mod diagnostics;
mod disk;
mod dsh_upstream;
mod error;
mod harness;
mod intel;
// Linux 启动期的输入法/locale 环境补齐（其他平台 no-op）。
mod linux_im;
mod logging;
mod mario;
mod market;
mod notes;
mod paths;
mod playwright;
mod remote;
mod search;
mod settings;
mod shots;
// 路径级单实例（Windows）：同一 exe 只跑一份，安装版与 dev 版并存。
#[cfg(windows)]
mod single_instance;
mod superpowers;
mod sync;
mod tools;
mod tray;
mod websearch;
mod window;

use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use harness::supervisor::{Event, Supervisor};
use settings::Settings;
// Linux 路线的 CEF runtime 装配（Windows 走 wry，不需要）。
#[cfg(target_os = "linux")]
use crate::cef::linux_cef_runtime;

/// 全局可变状态。设置的唯一持有者（IPC 读写都经过它），
/// 加上托管域自己的 supervisor/安装状态与搜索域索引。
/// 截屏域的 ShotsState 与侧车进程句柄（Laya/QWen）独立 manage
/// （commands 直接按类型取，见 tools/laya.rs、tools/qwen.rs）。
struct AppState {
    settings: Mutex<Settings>,
    harness: Arc<harness::commands::HarnessState>,
    search: Arc<search::SearchState>,
    remote: Arc<remote::commands::RemoteState>,
}

/// 读设置快照：托管的启动/安装计划都以它为准。
/// 拿锁只做 clone，不做任何重活（编码规范 §6）。
fn settings_snapshot(app: &AppHandle) -> error::Result<Settings> {
    let state = app.state::<AppState>();
    // 先绑定再返回：锁守卫是 tail 表达式临时值时活得比 state 长，会误报。
    let snapshot = state
        .settings
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    Ok(snapshot)
}

/// 前端监听 supervisor 状态与日志的通道。
const EVENT_CHANNEL: &str = "harness://event";

/// IPC：应用元信息。状态栏与关于页的唯一版本来源。
#[tauri::command]
fn app_meta(app: tauri::AppHandle) -> AppMeta {
    let package = app.package_info();
    AppMeta {
        name: package.name.clone(),
        version: package.version.to_string(),
        // PackageInfo 没有 identifier 字段，标识符在运行时配置里。
        identifier: app.config().identifier.clone(),
        // 运行平台（"windows" / "linux" / "macos"）。Linux 走 CEF 内嵌
        // Chromium 时，窗口拖拽与最小化要由前端自己实现（CEF 把浏览器
        // reparent 进 GTK content 区的 X11 子窗口，GTK toplevel 收不到
        // 指针事件，Tauri 内置拖拽与 GTK4-X11 图标化都失效）。
        // 详见 src/lib/window/linuxWindow.ts。
        platform: std::env::consts::OS.to_string(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppMeta {
    name: String,
    version: String,
    identifier: String,
    platform: String,
}

/// 退出并立即重启千寻（数据备份还原后的生效入口：还原出的设置、
/// 热键、托盘、网关等运行时副作用靠完整重启加载干净）。
/// `restart` 不返回——进程在这里终结，由启动器重新拉起。
#[tauri::command]
fn app_restart(app: tauri::AppHandle) {
    app.restart();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 输入法/locale 环境补齐（Linux）：必须早于任何 GTK/CEF 初始化——
    // 进程从 tty/SSH 侧启动时不继承图形会话的 XMODIFIERS/GTK_IM_MODULE，
    // GTK 的 IM 模块与 XIM 连接都在初始化时读这些变量，晚了就接不上。
    // 其他平台 no-op。
    linux_im::ensure_input_method_env();
    // 路径级单实例（Windows，为什么不用官方插件见模块文档）。挂链首：
    // 第二实例必须在任何插件副作用（热键注册等）之前退场。
    #[cfg(windows)]
    let builder = tauri::Builder::default().plugin(single_instance::init(|app| {
        // 第二次启动只唤醒已运行的实例。千寻托管着 DSH，
        // 两个实例同时拉起服务会互相打架——从第一天就挡住。
        // 轻量模式下唤醒 = 退出轻量模式进 UI。
        if window::is_light_mode() {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(failure) = window::exit_light_mode(&handle).await {
                    crate::logging::log("warn", &format!("唤醒进入 UI 失败：{failure}"));
                }
            });
        } else if let Some(existing) = window::front(app) {
            window::reveal(&existing);
        }
    }));
    #[cfg(not(windows))]
    let builder = tauri::Builder::default();
    // Tauri 3：runtime 必须显式选择（v2 的默认 wry feature 已移除），
    // 不选会报 RuntimeNotConfigured。两条路线按目标平台分家：
    //   Windows → wry（系统 WebView2，Chromium 内核由 Edge 提供）
    //   Linux   → tauri-runtime-cef（内嵌 Chromium，CEF 154.x）
    // 依赖也按 target 拆开了（见 Cargo.toml），避免 Linux 上把 WebKitGTK
    // 一起拖进来。
    #[cfg(windows)]
    let builder = builder.runtime(tauri_runtime_wry::Wry::default());
    #[cfg(target_os = "linux")]
    let builder = builder.runtime(linux_cef_runtime());
    builder
        .plugin(tauri_plugin_opener::init())
        // 原生目录选择器（搜索页选根目录，替代手输绝对路径）。
        .plugin(tauri_plugin_dialog::init())
        // 截屏热键：注册在 Rust 侧（设置驱动），触发即 capture + 拉起每屏覆盖窗。
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        shots::commands::start_session(app);
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_clipboard_manager::init())
        // 开机自启（托盘「开机自启」勾选项）：写 HKCU Run 键；勾选态
        // 与切换结果都以 is_enabled 回读注册表为准，不走设置文件。
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .setup(|app| {
            let handle = app.handle();

            logging::init(paths::log_path(handle)?);
            // 让 fff-core 内 16 处 `log::*` 复活（汇总 §7.2）：env_logger 是
            // 最轻量方案，落 stderr 不与文件 logging 冲突；失败兜底不阻断
            // 启动（双 init 也无害）。
            let _ = env_logger::Builder::from_env(
                std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()),
            )
            .try_init();
            // tauri#16189 workaround：销毁 CEF 遗留的 GLib work source，
            // 否则 Linux 主线程空闲也吃满 1 核（详见 cef.rs 函数文档）。
            // 时机：主线程、cef::initialize 之后（setup 满足）。
            #[cfg(target_os = "linux")]
            {
                let destroyed = crate::cef::destroy_chromium_work_source();
                if destroyed == 0 {
                    logging::log(
                        "warn",
                        "未找到 Chromium GLib work source，主线程可能空转（tauri#16189）",
                    );
                } else {
                    logging::log(
                        "info",
                        &format!(
                            "已销毁 Chromium GLib work source x{destroyed}（tauri#16189 workaround）"
                        ),
                    );
                }
            }
            let loaded = settings::load(handle)?;
            let autostart = loaded.dsh.autostart;
            if let Some(geometry) = loaded.window.geometry.clone() {
                window::restore(handle, &geometry);
            }
            if loaded.window.start_minimized {
                if let Some(front) = window::front(handle) {
                    let _ = front.hide();
                }
            }

            // 兜底亮窗：主窗以隐藏创建（tauri.conf visible:false），正常
            // 由前端就绪后亮窗；若前端迟迟没起来（如 dev server 未就绪），
            // 20 秒后强制亮出，宁可看到错误页也不让应用「隐身」。
            {
                let handle = handle.clone();
                let start_minimized = loaded.window.start_minimized;
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                    if start_minimized {
                        return;
                    }
                    if let Some(front) = window::front(&handle) {
                        if !front.is_visible().unwrap_or(true) {
                            let _ = front.show();
                            let _ = front.set_focus();
                        }
                    }
                });
            }

            let supervisor = Supervisor::new()?;
            app.manage(AppState {
                settings: Mutex::new(loaded),
                harness: Arc::new(harness::commands::HarnessState::new(Arc::clone(
                    &supervisor,
                ))),
                search: Arc::new(search::SearchState::new()),
                remote: Arc::new(remote::commands::RemoteState::default()),
            });
            // 侧车进程句柄必须按自有类型独立 manage：laya.rs/qwen.rs 的
            // 命令用 app.state::<LayaProcState>() 按类型键查找，塞在
            // AppState 字段里查不到——点「启动」即 panic（实测踩坑）。
            app.manage(tools::laya::LayaProcState::default());
            app.manage(tools::qwen::QwenProcState::default());
            app.manage(shots::commands::ShotsState::default());
            app.manage(disk::DiskScanManager::default());
            app.manage(intel::scheduler::IntelRuntime::default());
            app.manage(intel::digest::DigestRuntime::default());
            forward_events(handle, &supervisor);
            // 情报域：启动补抓（当天一次，docs/17）+ 过期天文件清理。
            intel::scheduler::spawn_startup(handle.clone());
            // 远程/回环双端网关：setup 即占位监听回环网关端口（默认
            // release 23090 / debug 23091，DSH 页 iframe 立刻有稳定地址），
            // 启用远程时再额外绑 LAN。DSH 就绪事件由 forward_events
            // 同步触发，热更新上游。
            tauri::async_runtime::spawn(remote::commands::sync(handle.clone()));
            tray::build(handle)?;

            // 截屏热键随设置恢复（空串 = 不注册；失败不阻断启动，日志可见）。
            {
                let accel = settings_snapshot(handle)?.hotkeys.screenshot;
                if !accel.is_empty() {
                    if let Err(failure) = shots::commands::set_hotkey_impl(handle, &accel) {
                        logging::log("warn", &format!("恢复截屏热键失败：{failure}"));
                    }
                }
            }

            // 桥自愈：部署过但插件文件被 DSH 重装清掉时静默补齐（M6）。
            bridge::commands::heal(handle);

            // 内置联网搜索：安装包自带能力，启动时幂等确保部署（文件 + patch）。
            websearch::commands::ensure(handle);

            // 内置 playwright 工具（MCP 版 browser use）：vendor 三件套 +
            // dsh-mcp-client patch 条目，浏览器选择随环境页 moli 设置对齐。
            playwright::commands::ensure(handle);

            // 内置 Superpowers 技能：vendored 技能树 + bootstrap 注入插件，
            // 启动时幂等确保部署（文件 + patch 两行）。
            superpowers::commands::ensure(handle);

            // 关闭 WebView2 浏览器加速键：Ctrl+Shift+C 不再误开 devtools
            // 元素选择器、Ctrl+Shift+V 不再触发「原样粘贴」（双重粘贴的
            // 元凶）。同时把主题色方案设为 AUTO（prefers-color-scheme
            // 跟随 OS，「跟随系统」主题才能在暗色系统下生效）。
            // 开发者工具保留：F12 / Ctrl+Shift+I 由前端显式开关。
            #[cfg(windows)]
            if let Some(main) = app.get_webview_window("main") {
                window::apply_webview_preferences(&main);
            }

            // 远程网关：设置里启用过就恢复监听（上游 origin 等 DSH 就绪事件补）。
            tauri::async_runtime::spawn(remote::commands::sync(handle.clone()));

            // 远程同步客户端（R4）：配置齐则周期与 /api/sync/* 对账
            // （vault 笔记 + dsh-home AGENTS.md / skills/**），未配置时空转。
            tauri::async_runtime::spawn(sync::remote::service(handle.clone()));

            if autostart {
                // 自启在后台走：窗口先见面，DSH 就绪与否由状态事件汇报。
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(failure) = harness::commands::start_managed(&handle).await {
                        logging::log("warn", &format!("自启 DSH 失败：{failure}"));
                    }
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            let label = window.label().to_owned();
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    // 「关到托盘」只约束主窗；独立窗口/覆盖窗/贴图窗的
                    // 关闭就是关闭（终端域已移除，独立窗无需关闭确认）。
                    if label == "main" {
                        window::on_close_requested(window, api);
                    }
                }
                tauri::WindowEvent::Destroyed => {
                    if label.starts_with(shots::commands::OVERLAY_LABEL_PREFIX) {
                        shots::commands::overlay_closed(window.app_handle());
                    }
                    if label.starts_with(window::STANDALONE_PREFIX) {
                        window::on_standalone_destroyed(window.app_handle(), &label);
                    }
                }
                tauri::WindowEvent::ThemeChanged(_) => {
                    // OS 深浅色切换：重设 webview 配色 + 广播事件，
                    // 「跟随系统」主题立即切换。
                    window::on_theme_changed(window.app_handle());
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_meta,
            app_restart,
            diagnostics::app_diagnostics,
            backup::commands::backup_export,
            backup::commands::backup_inspect,
            backup::commands::backup_restore,
            settings::commands::settings_get,
            settings::commands::settings_update,
            harness::commands::harness_environment,
            harness::commands::harness_status,
            harness::commands::harness_proxy_url,
            harness::commands::harness_start,
            harness::commands::harness_stop,
            harness::commands::harness_restart,
            harness::commands::harness_install,
            harness::commands::harness_install_node,
            harness::commands::harness_log,
            harness::commands::harness_recovery_status,
            harness::commands::harness_recover_known_good,
            harness::commands::harness_safe_mode_start,
            disk::disk_home,
            disk::disk_scan,
            disk::disk_scan_stream,
            disk::disk_scan_stop,
            disk::disk_clean,
            search::commands::search_open,
            search::commands::search_status,
            search::commands::search_files,
            search::commands::search_content,
            search::commands::search_cancel,
            search::commands::search_wait_ready,
            search::commands::search_list_drives,
            search::commands::search_read_file,
            search::commands::search_open_guard,
            shots::commands::shots_capture,
            shots::commands::shots_start,
            shots::commands::shots_window_at,
            shots::commands::shots_overlay_ready,
            shots::commands::shots_set_hotkey,
            shots::commands::shots_clear_hotkey,
            shots::commands::shots_copy_clipboard,
            shots::commands::shots_save,
            shots::commands::shots_pin,
            shots::commands::shots_close_overlays,
            shots::commands::shots_open_pin,
            window::app_toggle_devtools,
            window::system_theme,
            window::window_work_area,
            window::window_spawn_view,
            window::window_open_external,
            notes::commands::notes_list,
            notes::commands::notes_read,
            notes::commands::notes_save,
            notes::commands::notes_create,
            notes::commands::notes_delete,
            notes::commands::notes_init,
            notes::library::notes_search,
            notes::library::notes_trash_list,
            notes::library::notes_restore,
            notes::library::notes_purge,
            notes::library::notes_save_asset,
            notes::library::notes_read_asset,
            notes::remote_api::notes_upload_blob,
            notes::remote_api::notes_fetch_blob,
            notes::remote_api::notes_versions,
            notes::remote_api::notes_restore_version,
            notes::remote_api::notes_hard_delete,
            intel::commands::intel_topics,
            intel::commands::intel_topic_day,
            intel::commands::intel_articles,
            intel::commands::intel_digest_status,
            intel::commands::intel_digest_start,
            intel::commands::intel_days,
            intel::commands::intel_refresh,
            intel::commands::intel_save,
            intel::commands::intel_unsave,
            intel::commands::intel_favorites,
            intel::commands::intel_mark_read,
            mario::commands::mario_state_append,
            mario::commands::mario_state_list,
            mario::commands::mario_state_read,
            mario::commands::mario_state_write,
            bridge::commands::bridge_deploy,
            bridge::commands::bridge_status,
            bridge::commands::plugins_list,
            websearch::commands::websearch_deploy,
            websearch::commands::websearch_status,
            playwright::commands::playwright_deploy,
            playwright::commands::playwright_status,
            superpowers::commands::superpowers_deploy,
            superpowers::commands::superpowers_status,
            tools::moli::moli_status,
            tools::laya::laya_status,
            tools::laya::laya_start,
            tools::laya::laya_stop,
            tools::qwen::qwen_status,
            tools::qwen::qwen_start,
            tools::qwen::qwen_stop,
            market::market_installed,
            market::market_install,
            market::market_remove,
            market::market_unpin,
            market::market_sync_pinned,
            remote::commands::remote_interfaces,
            remote::commands::remote_status,
            remote::commands::remote_pair,
            remote::commands::remote_revoke,
            remote::commands::remote_self_check,
            remote::commands::server_status,
            remote::commands::server_configure,
            remote::commands::server_pair_create,
            remote::commands::server_device_list,
            remote::commands::server_device_revoke,
            remote::commands::mail_send,
            sync::commands::sync_status,
            sync::commands::sync_init,
            sync::commands::sync_pull,
            sync::commands::sync_push,
            sync::remote::sync_remote_now,
            sync::remote::sync_remote_status,
        ])
        .build(tauri::generate_context!())
        .expect("千寻初始化失败")
        .run(|_app, event| {
            // 零窗口瞬间的退出防护：主窗重建的销毁间隙，以及用户主动
            // 「退出 UI」进入轻量模式（进程只留核心，窗口由「进入 UI」
            // 或托盘/二次启动按需重建）。app.exit(0)（托盘退出）走
            // Some(code) 不受影响；app.restart() 的 RESTART_EXIT_CODE
            // 连 prevent 都被框架忽略——两条正经退出路径都安然无恙。
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                if window::is_rebuilding() || window::is_light_mode() {
                    api.prevent_exit();
                }
                return;
            }
            if matches!(event, tauri::RunEvent::Exit) {
                // 正经退出（含托盘退出）收割 Laya / QWen 侧车：
                // 只杀千寻启动的实例。
                tools::laya::kill_owned(_app);
                tools::qwen::kill_owned(_app);
            }
        });
}

/// 把 supervisor 事件转发给前端（emit）与托盘（状态反射）。
/// 单独一个任务常驻：broadcast 接收端不活跃时事件自然丢弃，不积压。
fn forward_events(app: &AppHandle, supervisor: &Arc<Supervisor>) {
    let handle = app.clone();
    let mut events = supervisor.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            let Ok(event) = events.recv().await else {
                // 发送端随 supervisor 存活到进程结束；循环退出即异常路径。
                break;
            };
            match &event {
                Event::Status(status) => {
                    tray::reflect_status(status);
                    // DSH 就绪/停止触发网关同步：上游 origin 出现或消失，
                    // 回环 iframe 与 LAN 设备共享同一套更新。
                    if matches!(
                        status,
                        harness::supervisor::Status::Ready { .. }
                            | harness::supervisor::Status::Stopped
                    ) {
                        tauri::async_runtime::spawn(remote::commands::sync(handle.clone()));
                    }
                    let _ = handle.emit(EVENT_CHANNEL, &event);
                }
                Event::Log { .. } => {
                    let _ = handle.emit(EVENT_CHANNEL, &event);
                }
            }
        }
    });
}
