# 32-rpi 本地安装与 rpi-web 部署记录

> 记录 2026-11-16 在本机（Windows x64，Rust nightly 1.101、Node 24）从源码安装 `rpi`（pi-rust）
> 与 `rpi-web`（rpi-package）扩展并启动 Web 工作台的全过程、结论与坑点。
> 面向：需要在千寻项目里复用 rpi / rpi-web 的维护者。

## 1. 任务与代码库定位

用户诉求：分析 `E:\git\ai\pi-rust` 并安装；同时考虑安装
`E:\git\ai\rpi\rpi-package\packages\rpi-web`；安装完成后启动 Web。

⚠️ 路径纠正：用户给的 `E:\git\ai\pi-rust` **不存在**。实际两个仓库都在 `E:\git\ai\rpi\` 下：

| 仓库 | 路径 | HEAD（2026-11-16 安装时） | 工作区 |
| --- | --- | --- | --- |
| pi-rust（宿主/CLI） | `E:\git\ai\rpi\pi-rust` | `ecc441ce` feat(tools): bash description param + real write diffs (#333) | clean，`main` |
| rpi-package（扩展包集） | `E:\git\ai\rpi\rpi-package` | `7bac19d` Merge pull request #299 from pi-rust/feat/web-slim-ui | clean，`main` |

## 2. pi-rust 架构分析

`pi-rust` 是 **library-first 的 Rust 编码 agent 运行时**，workspace 11 个 crate
（`E:\git\ai\rpi\pi-rust\Cargo.toml:3-30`），版本 `0.24.2`：

| Crate | 职责 |
| --- | --- |
| `rpi-telemetry` | 观测接口 / span / event 契约 |
| `rpi-ai` | 模型与消息类型、各 provider 协议、流式响应、faux provider |
| `rpi-runtime` | 可嵌入的模型目录、配置与凭证解析、认证状态机、thinking 选择、私有执行上下文 |
| `rpi-agent` | Agent Loop、工具调用、事件内容、取消与轮次回调 |
| `rpi-tools` | 内置工具与 `ExecutionEnv` 执行环境抽象 |
| `rpi-durable` | durable domain、runtime 写边界、JSONL / SQLite journal storage |
| `rpi-harness` | Pi 侧会话抽象、memory/JSONL session storage、上下文压缩、Loop 恢复 |
| `rpi-tui` | 终端组件、编辑器、布局、Markdown / transcript 渲染 |
| `rpi-plugin-sdk` | 动态库扩展使用的 **C ABI** 类型与注册接口（`RPI_PLUGIN_ABI_VERSION_UNIFIED = 4`，`crates/rpi-plugin-sdk/src/lib.rs:1730`） |
| `rpi-extensions` | 宿主扩展加载与跨 ABI 调用桥接 |
| `rpi-cli` | 配置、认证、资源发现、CLI / TUI、远程服务端与客户端 |

一次请求的主链路（`docs/architecture/overview.md`）：
`TUI Editor::submit` → `LaneHandle::prompt_text` → `AgentHarness::prompt_text` →
`run_agent_loop` → provider HTTP/SSE 流式 → `AssistantMessage` 工具执行 →
`ToolResultMessage` → 下一轮模型请求 → `AgentEvent` → `BroadcastEmitter` → transcript 渲染。

关键结论：

- **扩展不是源码内联，而是 C ABI 动态库**：`rpi-plugin-sdk` 固定 ABI 版本 4，
  扩展以 `cdylib` 形式被宿主 `dlopen`/LoadLibrary 加载，因此扩展与宿主**不需要同版本 Rust 编译器**，
  但需要 ABI 兼容（`crates/rpi-extensions/src/loader.rs:214`）。
- **宿主 CLI 不自带 Web**：`rpi --webserver` 是**扩展注册的 CLI flag**
  （`rpi-package/packages/rpi-web/src/plugin.rs:223-256`），宿主把未知 flag 转发给扩展。
- 配置目录是嵌套布局：`~/.rpi/agent/`（可用 `RPI_CODING_AGENT_DIR` 覆盖），
  扩展安装到 `~/.rpi/agent/extensions/`（`crates/rpi-cli/src/config.rs:67-88`、
  `crates/rpi-cli/src/install.rs:372-386`）。本机安装前 `~/.rpi` **完全不存在**，属全新安装。

## 3. rpi-web 架构分析

`rpi-package` 是扩展包 workspace（32 个 package），`rpi-web` 依赖方向为
`rpi-web → rpi-httpcore → rpi-extcore → 原生 rpi --mode rpc`（`rpi-package/AGENTS.md`）。

`rpi-web` 版本 `0.1.56`（`packages/rpi-web/Cargo.toml:2`），双形态：

- **原生扩展**：`crate-type = ["cdylib", "rlib"]`，库名 `rpi_web_extension`；
  通过 `rpi install rpi-web --path packages/rpi-web` 装进宿主。
- **独立可执行**：容器/部署场景单独发布 `rpi-web.exe` + `assets/`。

Rust 侧模块（`packages/rpi-web/src/`）：`plugin.rs`（宿主入口与 CLI flag）、
`server.rs`（HTTP 监听）、`config.rs`（`.rpi/web.json` 解析）、`startup.rs`、
`assets.rs`（前端资源清单）、`main.rs`（独立可执行入口）。

前端是 React 19 + Vite 6（`packages/rpi-web/frontend/package.json`），
构建产物落在 `packages/rpi-web/assets/`，**该目录不入 git**
（`rpi-package/.gitignore` 有 `packages/rpi-web/assets/`）。
`packages/rpi-web/build.rs:38-47`：若 `assets/index.html` 不存在，编译出的扩展**只带空资源表**，
服务器会渲染 "frontend not built" 页面 —— 所以源码安装**必须先跑前端构建**，否则 Web 打不开。

## 4. 安装执行步骤（实测）

### 4.1 构建 rpi CLI

```
cd E:\git\ai\rpi\pi-rust
cargo build --release -p rpi-cli --locked
```

产物 `target/release/rpi.exe`，复制到 `C:\Users\maxu\.cargo\bin\rpi.exe`（该目录已在 PATH）。

### 4.2 构建 rpi-web 前端

```
cd E:\git\ai\rpi\rpi-package\packages\rpi-web\frontend
npm ci && npm run build      # tsc --noEmit && vite build
```

### 4.3 安装 rpi-web 扩展

```
cd E:\git\ai\rpi\rpi-package
rpi install rpi-web --path packages/rpi-web
```

`rpi install --path` 的实现（`crates/rpi-cli/src/install.rs:283-364`）会：

1. 在临时目录写一个只含 `[dependencies] rpi_extension_dep = { package = "rpi-web", path = ... }` 的
   临时 workspace（`install.rs:1836-1858`）；
2. `cargo fetch` → `cargo metadata` → `cargo build --release --package rpi-web
   --target-dir <temp>/target`（`install.rs:1949-1964`）；
3. 从 cargo 的 JSON 消息里取 cdylib 实际落盘路径，事务式安装到
   `~/.rpi/agent/extensions/` 并写安装登记表（`install.rs:394-420`）。

⚠️ 注意：这是**临时 target 目录的冷构建**，不与 `rpi-package/target` 共享缓存，
且临时 workspace 没有 lock 文件 → 需要联网解析依赖。

### 4.4 启动 Web

```
cd <项目目录>
rpi --webserver=init     # 一次性生成 .rpi/web.json（不覆盖已有文件）
rpi --webserver          # 启动；终端打印 Status / Listen IP / Port / Open / Project
```

`--webserver` 与 `--web` 是同一入口的别名，且 `--webserver` **不能**与 `--acp` / `--webui` /
`--server` 同用（`packages/rpi-web/src/plugin.rs:98-119`）。
宿主还会把自己的 `--port` / `--bind` 转发给 Web，因此临时换端口无需改文件：
`rpi --webserver --port 3031`。

配置优先级：内置默认 → `~/.rpi/agent/web.json` → 项目 `.rpi/web.json` → 命令行。
JSON 内路径相对**配置文件所在目录**解析。

## 5. 已知坑点清单

| 坑 | 说明 | 处置 |
| --- | --- | --- |
| 源码路径不存在 | `E:\git\ai\pi-rust` 无此目录，实际在 `E:\git\ai\rpi\pi-rust` | 已按实际路径操作 |
| 前端未构建 | `assets/` 不入 git，直接编译扩展会得到空资源表 | 必须先 `npm run build` |
| 扩展冷构建 | `rpi install --path` 用临时 target，编译慢（分钟级） | 放后台任务跑 |
| SDK 版本 pin | `rpi-package/Cargo.toml` 固定 `rpi-plugin-sdk = "=0.3.20"`；注释说明 0.3.x 后期版本把裸 ABI 字符串操作改为 unsafe | 勿随意升 SDK |
| Windows DLL 占用 | 已加载的 DLL 不能被覆盖；`rpi dev` 用带哈希的 `.dev` 目录做版本化 staging | 重装前先停服务 |
| 会话空闲回收 | Web 30 分钟无请求会关掉空闲 native host（进程被关，会话记录保留） | `.rpi/web.json` 里 `"sessionTimeoutSeconds": 0` 可关闭 |
| 未配密码 | 默认无登录密码，仅监听 127.0.0.1 | 要对外暴露必须先配 `allowedHosts` 与密码 |
| `.rpi/` 进版本库 | 项目内 `.rpi/web.json` 是本地文件 | 已在千寻 `.gitignore` 加 `.rpi/` |

## 6. 实测结果（2026-11-16，本机）

### 6.1 已完成

| 步骤 | 命令 | 结果 |
| --- | --- | --- |
| 工具链 | — | cargo/rustc 1.101.0-nightly、node v24.19.0、npm 11.17.0、git 2.53.0 |
| 前端构建 | `npm ci && npm run build`（`packages/rpi-web/frontend`） | ✅ 73.9s，`packages/rpi-web/assets/` 产出 67 个文件（含 index.html） |
| CLI 构建 | `cargo build --release -p rpi-cli --locked`（`pi-rust`） | ✅ 209.7s，产物复制到 `C:\Users\maxu\.cargo\bin\rpi.exe`，`rpi --version` = **rpi 0.24.2** |
| 扩展安装 | `rpi install rpi-web --path packages/rpi-web`（在 rpi-package 根） | ✅ 73.3s，安装为 `C:\Users\maxu\.rpi\agent\extensions\rpi_web_extension.dll`（冷构建临时 target） |
| 项目配置 | `rpi --webserver=init`（在千寻仓库根） | ✅ 生成 `E:\develop\dsh-workspace\qianxun\.rpi\web.json` |
| 启动 | `rpi --webserver --port 3030`（cwd=千寻仓库） | ✅ **Running**，监听 127.0.0.1:3030，无密码 |
| 探活 | `GET /` / `GET /api/v1/health` / `GET /api/v1/capabilities` | ✅ 200；`{"ok":true,"service":"rpi-web","protocol":"rpi"}` |
| 浏览器 | Playwright 打开 http://127.0.0.1:3030/ | ✅ React 前端正常渲染：项目树 qianxun、模型 `Claude Opus 4.8`、状态 `ready`；自动建了一个 session 并成功拉起 `rpi --mode rpc` 子进程 |

运行态（本次）：`rpi.exe --webserver --port 3030`，pid 42668，日志
`E:\develop\dsh-workspace\qianxun\.tmp\logs\rpi-web-server_20261116-170442.log`，
状态机文件 `.tmp/logs/rpi-web-server.json`（pid/port/url/log/project）。

`.rpi/` 已加入千寻 `.gitignore`，不污染仓库。

### 6.2 关键坑：没有模型凭证时宿主根本起不来

`rpi` 在**模型解析阶段**（`crates/rpi-cli/src/app.rs:400-417`，`resolve_with_extensions`）就要求凭据，
这一步早于 Web/扩展的模式分发（`app.rs:526`）。因此：

- `rpi --webserver=init` 与 `rpi --webserver` 在**没有任何 API key** 时都会直接退出：

  ```
  error: No API key. Set one of: models.json apiKey, OPENAI_API_KEY / ANTHROPIC_API_KEY /
         ANTHROPIC_AUTH_TOKEN env, --api-key, or `rpi auth login`
  Provide credentials via one of: ...
  ```

- 兜底做法：给宿主进程一个**占位 key**（本次用 `ANTHROPIC_API_KEY=placeholder-not-a-real-key`
  只注入进程环境，不落盘任何配置文件），服务器即可正常启动、UI 可用；
  但真正发消息时会被 provider 拒绝（401）。

- 正规做法（README「First conversation」）：在 Web UI 的 **Provider auth** 里配 API key，
  或写 `~/.rpi/agent/auth.json`（`rpi auth login`）/ `~/.rpi/agent/models.json` 的 `apiKey` 字段，
  或用 `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` 环境变量。
  优先级：`--api-key` > `~/.rpi/auth.json` > `models.json.apiKey` > provider 环境变量
  （`crates/rpi-cli/README.md:33-43`）。

- 本机现状（**当时**）：环境变量里没有任何 provider key，`~/.rpi/` 下只有本次装出来的
  `agent/extensions/rpi_web_extension.dll` 和 `agent/native-packages.json`，**没有** auth.json/models.json。
  ⇒ Web 工作台可用，**但还没有可用的模型**。需要用户决定用哪家 provider。
  ⛔ 已撤回（2026-11-16）：同日晚间已按用户要求接入 DSH 的 MiniMax-M3.1-Flash，见 §8。

### 6.3 其它注意事项

- 默认只监听 127.0.0.1、无访问密码。Web 的访问密码用 `RPI_WEB_PASSWORD`，
  Host 白名单用 `RPI_WEB_ALLOWED_HOSTS`，与模型 API key 是两回事。
- 空闲 30 分钟会回收 native host 子进程（会话记录保留）；
  想常驻可在 `.rpi/web.json` 里加 `"sessionTimeoutSeconds": 0`，或命令行 `--session-timeout 0`。
- 每次发消息会拉起独立 `rpi --mode rpc` 子进程；这些子进程继承宿主进程环境变量，
  所以占位 key 也会被它们继承。

## 7. 未闭环 / 需用户决定（已确认 2026-11-16）

- **模型凭证 → 已接入 MiniMax（2026-11-16 晚，详见 §8）**：先前「暂不配置，只用界面」的占位 key 方案已停用。
  当前由 `~/.rpi/agent/models.json` 提供 `minimax-cn` provider（key 来自 DSH 凭据文件），默认模型
  `MiniMax-M3.1-Flash`。换 key / 换 provider 的可选路径：
  - Web UI → **Provider auth** 面板填 key（写入 `~/.rpi/agent/auth.json`）；
  - `~/.rpi/agent/models.json` 写 provider 的 `apiKey`（适合自建网关/兼容端点）；
  - 环境变量 `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`；
  - 换 key 后需**重启 Web 进程**（环境变量只在启动时读取）。
- **暴露范围 → 保持仅本机**：监听 `127.0.0.1:3030`，不设访问密码，不加 Host 白名单。
  若将来要局域网访问，需同时设 `RPI_WEB_PASSWORD` 与 `RPI_WEB_ALLOWED_HOSTS`，并 `--bind 0.0.0.0`。
- **常驻策略**：当前是手动后台进程（pid 记录在 `.tmp/logs/rpi-web-server.json`），
  尚未做开机自启 / 服务化。



## 8. 复用 DSH 已配置的 MiniMax-M3.1-Flash（2026-11-16 晚）

用户追问：能否直接用 DSH（`C:\Users\maxu\.qianxun\dsh-home`）里配好的 minimax m3.1 flash。结论：**可以**，
且已接完并端到端验证。

### 8.1 为什么能复用

- DSH 侧的 MiniMax CN provider 走 **Anthropic 协议**：`baseUrl = https://api.minimaxi.com/anthropic`，
  `api = anthropic-messages`，凭据取自环境变量 `MINIMAX_CN_API_KEY`
  （DSH 凭据文件 `C:\Users\maxu\.qianxun\dsh-home\.credentials.yaml`）。
- rpi 侧 `models.json` 的 `ProviderConfig` 支持 `api` / `baseUrl` / `apiKey` / `authHeader` / `headers` / `models`
  （`pi-rust/crates/rpi-runtime/src/config.rs:75-92`）；其中 `authHeader: true` 会把 key 包成
  `Authorization: Bearer <key>`（`crates/rpi-runtime/src/provider.rs:995-1004`），
  这正是 MiniMax 的 Anthropic 兼容端点要求的形态（否则走 `x-api-key`，端点不认）。
- 因此**同一个 key 可以原样喂给 rpi**，无需另买额度、无需改 DSH 配置。

### 8.2 实测结果

| 验证 | 方式 | 结果 |
| --- | --- | --- |
| 端点连通性 | POST `https://api.minimaxi.com/anthropic/v1/messages`，model `MiniMax-M3.1-Flash`，header `authorization: Bearer <key>` + `anthropic-version: 2023-06-01`（脚本 `.tmp/probe/probe_minimax.py`） | ✅ HTTP 200，回 `MiniMax-M3.1-Flash` / 文本 `PONG` / usage input 11、output 16 |
| CLI 一次性调用 | `rpi --model minimax-cn/MiniMax-M3.1-Flash -p "只回复两个字：可用"`（脚本 `.tmp/probe/test_rpi_model.py`） | ✅ exit 0，输出 `可用` |
| Web 端到端 | 浏览器打开 `http://127.0.0.1:3030/` → 模型显示 `MiniMax-M3.1-Flash`、thinking `medium` → 发「只回复三个字：接通了」 | ✅ 助手消息返回 `接通了`（截图 `C:\Users\maxu\.playwright-mcp\rpi-web-minimax-20261116.png`） |

### 8.3 落地配置（都在用户目录，不进仓库）

| 文件 | 内容 |
| --- | --- |
| `~/.rpi/agent/models.json` | provider `minimax-cn`：`api=anthropic-messages`、`baseUrl=https://api.minimaxi.com/anthropic`、`authHeader=true`、`apiKey=<DSH 的 key>`；models：`MiniMax-M3.1-Flash`、`MiniMax-M3`（contextWindow 1000000 / maxTokens 524288 / reasoning true） |
| `~/.rpi/agent/settings.json` | `{"defaultProvider":"minimax-cn","defaultModel":"MiniMax-M3.1-Flash","defaultThinkingLevel":"medium"}`（字段语义见 `crates/rpi-cli/src/settings.rs:1-9,89,375-434`；项目 `.rpi/settings.json` 可覆盖全局） |

配套脚本（均在 `.tmp/probe/`，不落仓库）：
`setup_minimax_provider.py`（从 DSH 凭据文件程序化取 key 并写上面两个文件，**不打印 key**）、
`probe_minimax.py`（端点直连探测）、`test_rpi_model.py`（CLI 一次性验证）、
`start_web.py`（启动脚本已改造：**只有** `models.json` 里没有真实 key 时才注入占位 key）、
`stop_web.py`（停服前校验命令行确为 `rpi --webserver` 才动手）。

### 8.4 凭据与回退

- key 只落在用户目录 `~/.rpi/agent/models.json`（**不在**千寻仓库、不入 git）；
  DSH 的 `.credentials.yaml` 保持原样，未改动。
- 回退：删掉 `~/.rpi/agent/models.json`（并去掉 settings.json 里的 `defaultProvider`/`defaultModel`）
  即可回到「只有界面、无模型」的状态。

### 8.5 当前运行态（更新）

- 服务：`rpi --webserver --port 3030`（cwd = 千寻仓库），pid **26432**，
  日志 `.tmp/logs/rpi-web-server_20261116-172226.log`，状态机 `.tmp/logs/rpi-web-server.json`。
- 占位 key 方案已停用（旧的 pid 42668 已按命令行校验后终止，其 `--mode rpc` 子进程随之退出）。
