# AGENTS.md — Agent 工作约定（千寻项目）

面向自动化 agent（Claude Code、Codex、DSH agent 等）在此项目协作时的必读规则。
人类维护者可忽略本文件。

---

## 0. 项目初衷与定位（2026-10-26 用户定）

千寻的终态是**用户个人的代码工作台**：在这里可以自由实现所有软件需求、自由组合各种功能、探索所有想法。它与 agent 底层的关系是**承载而非替代**——当前底层是 DSH，但底层本身可替换。

- UI 形态不锁定 Tauri：Makepad 等 Rust 原生 UI 方案在候选清单内。
- agent 底层不锁定 DSH：可嵌入内核（octos、pi_agent_rust 等）的评估分析见 `E:\git\ai\ai_analyse\docs\`。
- 新功能先问一句：它是否让千寻更接近「自由组合的工作台」，而不是又一个孤立工具页。

---

## 1. 临时文件统一放 `.tmp/`

**严禁** 在 cwd 根（`E:\develop\dsh-workspace\qianxun\`）下直接写临时脚本/日志/缓存。

- 临时目录：`<cwd>/.tmp/`
- 已 git 忽略（`.gitignore` `.tmp/` + `.tmp/**`）
- 已 Vite watch 忽略（`vite.config.ts` `server.watch.ignored` 追加 `**/.tmp/**`）
- cargo/tauri 不监听 `src-tauri/` 之外，天然隔离
- ESLint/Prettier 默认只扫源与配置，不扫 `.tmp/`

**用法**：`path.join('.tmp', 'probe-name.ts')`，文件命名加前缀或场景便于事后清理。
**清理**：会话结束可 `Remove-Item -Recurse .tmp/* -ErrorAction SilentlyContinue`（目录保留，README 解释用途）。

---

## 2. 进程终止判定（最严红线）

**绝对不能 kill 用户进程**。判定规则按"是否我启动的"严格收敛：

| 路径包含                                                                   | 状态                      | 动作        |
| -------------------------------------------------------------------------- | ------------------------- | ----------- |
| `C:\Users\maxu\AppData\Local\qianxun\qianxun.exe`                          | 用户安装版                | 永远不动    |
| `C:\Program Files (x86)\Microsoft\EdgeWebView\*\msedgewebview2.exe`        | 系统 Edge/WebView2 运行时 | 永远不动    |
| `C:\Windows\System32\*`                                                    | 系统进程                  | 永远不动    |
| `C:\Program Files\Tencent\Weixin\Weixin.exe` 等非项目应用                  | 第三方                    | 永远不动    |
| `E:\develop\dsh-workspace\qianxun\src-tauri\target\debug\qianxun.exe`      | 我启的 debug 二进制       | 我可以 kill |
| `E:\develop\dsh-workspace\qianxun\.tmp\` 下任何 node/cmd 子进程            | 我启的 vite/子进程        | 我可以 kill |
| `E:\develop\dsh-workspace\qianxun\src-tauri\target\debug\build\*` 下 cargo | 我启的 cargo              | 我可以 kill |

**操作前必查**：`Get-CimInstance Win32_Process -Filter "ProcessId=$id"` → 看 `CommandLine` / `ExecutablePath`。
`Path` 字段在 `Get-Process` 中可读，但要看真实可执行文件路径（`ExecutablePath` 更可靠）。

**绝不能仅凭"看起来像我的进程"** 就 kill——曾经的踩坑记：把 release `qianxun.exe`（路径 `C:\Users\maxu\AppData\Local\qianxun\`）误判为可杀，破坏用户生产数据。规则：**路径不在当前 cwd 链下，绝不动**。

---

## 3. 提交规范

- Conventional Commits（`feat` / `fix` / `refactor` / `chore` / `docs` / `style` / `test` / `perf` / `build` / `ci` / `revert!`）
- 中文 commit body（仓库已习惯此风格）
- body 引用探针脚本（`e2e/probe-*.ts`）时**已删除**的可以保留引用，注明"已删"
- 多关注点拆 commit：CDP 基建、bug 修复、交互优化 分笔提交，便于 revert

---

## 4. 调试基建现状

千寻 v0.5.0 起，**debug 构建内置 Playwright CDP**（`main.rs` 隔离 WebView2 user-data-dir + `tauri.debug.conf.json` 注入 `additionalBrowserArgs`）。使用方式：

```bash
# 终端 1
pnpm dev

# 终端 2（任何工作目录均可）
npx tsx e2e/probe-xxx.ts
```

CDP 端口固定 **10222**（release 默认 0，不暴露）。user-data-dir 隔离在 `%LOCALAPPDATA%\com.qianxun.desktop\EBWebView-dev\`，与 release 完全独立。

**完整经验文档**（踩坑 4 个深层坑）：`docs/07-Tauri调试基建与CDP经验.md`。

**移动端真机调试**（Android/Flutter 踩坑知识库，活文档）：`docs/30-移动端调试笔记.md`——后续移动端相关调试问题可直接查询，或按文末模板新增条目。

**手机 UI 自动化**：点屏幕/填字/读树/截图统一用 `mobile-flutter/scripts/phone_ui.py`（uinput 虚拟触摸屏，免 ROOT）；⛔ 不要用 `adb shell input tap/text`——MIUI 拦输入注入（无 SIM 机器上必抛 SecurityException），细节见 docs/30 §3.5。

---

## 5. 项目命令速查

| 用途                           | 命令                                              | 端口 / 路径                                                           |
| ------------------------------ | ------------------------------------------------- | --------------------------------------------------------------------- |
| dev (HMR + debug 二进制 + CDP) | `pnpm dev`                                        | vite 5190 / qianxun debug / CDP 10222                                 |
| 前端 only dev                  | `pnpm dev:web`                                    | vite 5190                                                             |
| release build                  | `pnpm tauri build`                                | `src-tauri/target/release/qianxun.exe`                                |
| 全部检查                       | `pnpm all:check`                                  | prettier + eslint + svelte-check + vitest + cargo fmt + clippy + test |
| Rust 单测                      | `cargo test --manifest-path src-tauri/Cargo.toml` |                                                                       |
| e2e（spawn debug 二进制）      | `pnpm e2e:build && pnpm e2e`                      | fixture 自动 spawn，CDP 10222 保留                                    |

---

## 6. 项目结构要点

- `src/features/search/disk/DiskScan.svelte` — 磁盘扫描页（浅层模型 + 流式扫描）
- `src-tauri/src/disk.rs` — IPC 命令 + serde rename_all **必须包含 rename_all_fields**（见 docs/07）
- `src-tauri/crates/fff-core/src/disk.rs` — 扫描器，**前端契约只认浅层树**（`tree_root` 根带 children、子项 children=[]）
- `docs/` — 实战提炼文档（产品/架构/编码规范/Tauri 窗口/CDP 经验）
- `e2e/` — Playwright e2e 与 CDP 探针脚本
- `mobile/examples/` — 移动端 `mobile-access/` 的可复制示例（按场景分子目录）
- `mobile-flutter/scripts/phone_ui.py` — 手机 UI 自动化封装（uinput 点击/滑动 + uiautomator2 填字读树 + 截图）；`mobile-flutter/scripts/uinput_touch.c` — 虚拟 touchscreen 驱动源码（详见 docs/30 §3.5）
- `.tmp/` — agent 调试临时文件

### 移动端 mobile-access 写法

- **用户态**写到 `<DSH_HOME>/mobile-access/custom.{css,js}`，**绝不让 agent 直接改这里**——这是用户数据目录，复制/删除由用户决定。
- **agent 提供的能力**写到 `mobile/examples/<scenario>/custom.{css,js}`，文档 (`docs/05-移动端定制指南.md`) 引导用户复制。
- 契约：`window.qxMobile.register(({ root }) => { ...; return 清理函数 })`（详见 docs/05 §3）。定制 UI 进 root，**不**直接改 DSH 节点结构（升级易碎、热替换无法回滚）。需要增强 DSH 元素时调它的公开方法（`scrollIntoView` / className / `addEventListener`）即可，**不**做 DOM 插入/移动。

---

## 7. 文案风格（UI 文本）

用户 2026-11-16 定：**简洁不啰嗦，非必要不添加**。

- **只写必要信息**：标题 + 状态 + 动作。删掉一段后，用户仍能判断「发生了什么 / 下一步做什么」就够了。
- **能删就删**：不写解释性句子、操作教程、原理说明、免责说明、营销语。
- **不重复**：标题已表达的，不再用副标题重复；行内已显示的，段头不再显示第二次；按钮文案不重复上方说明。
- **空态**只写「现在是什么」+ 一个动作按钮，不写教程段落。
- **错误文案**只写「问题 + 一个可执行动作」，不写背景推测、不堆多句解释。
- **提示语**（hint / tooltip / placeholder）要短；placeholder 不写长格式示例。
- 动笔前先在同屏找同类文案对齐；改一处就顺手改同义的重复处。
- 例外：日志/调试输出、协议与安全合规提示、破坏性操作的确认说明，不受本节限制。

---

## 8. 私有服务器信息与凭据（开源红线）

- 本仓库**开源**：真实服务器地址、端口、SSH 账号密码、配对 token 等**只写** `.local/servers.md`（云端 + 公司内网 + 局域网端点总账，含「脱敏映射表」）与 `.local/dev-endpoints.json`（探针端点真实值）；`.local/` 已 gitignore，绝不入库。
- 代码 / 测试 / docs / commit 一律禁止出现新的真实端点或凭据；示例与测试用占位：RFC5737 `192.0.2.x`、假值 `192.168.1.9`、`<user>@` 占位账号。仓库占位 ↔ 真实值对照见 `.local/servers.md` 映射表。
- 连真实服务器 / 网关前**先读** `.local/servers.md`；探针端点可被环境变量覆盖（`QX_GATEWAY` / `QX_MOBILE_ACCESS` / `QX_LAN_HOST` 等，加载器 `mobile-flutter/scripts/_endpoints.py`）。
- Android release 包白名单 `mobile-flutter/android/app/src/main/res/xml/network_security_config.xml` 只放占位 IP；本机自用打包前临时改回真实 IP，该改动不入库。
- 历史 commit 中曾入库的网关配对 token 视为已泄露：须在网关侧轮换；今后任何凭据不入库。
