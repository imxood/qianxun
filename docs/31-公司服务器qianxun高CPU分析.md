# 31 - 公司服务器 qianxun 进程高 CPU 分析（2026-11-16）

> 结论：**~199% CPU 不合理，是两个独立 bug 各吃满 1 核**，不是负载、不是 debug 构建的正常代价。
> ① 情报正文抽取 `html_to_text` 死循环（已实锤复现）；② CEF 遗留 GLib work source 致事件泵空转
> （初判 X11/托盘触发，后实锤为上游 [tauri-apps/tauri#16189](https://github.com/tauri-apps/tauri/issues/16189)，见 §3.2）。
> **两个 bug 均已修复并于 2026-11-16 重启验证通过**（主线程 99.8%→0.4%，tokio worker 100%→0%，见 §6）。
> 本文区分【实测】与【推断】；复现命令见 §7。

## 1. 现场环境【实测】

| 项 | 值 |
| --- | --- |
| 主机 | 公司内网 Linux（`.local/servers.md` 之 192.168.20.3），omarchy/Arch，20 核，Hyprland（Wayland）+ XWayland，`DISPLAY=:0` |
| 进程 | PID 726491，`./src-tauri/target/debug/qianxun`，cwd `/home/maxu/qianxun-src`（**debug 构建**，非 git 仓库） |
| 启动 | 2026-11-14 00:02:49 左右（etime 2-10:06 @ 11-16 10:09） |
| 数据目录 | `QIANXUN_DATA_DIR=/home/maxu/qianxun-verify-data`；日志 `logs/qianxun.log` |
| 依赖版本 | `tauri-runtime-cef 3.0.0-alpha.7`、`tauri-winit-gtk4 0.31.0-beta.3`（Cargo.lock） |
| 负载 | load 3.0 / 20 核；全机影响小，但白烧 2 核 + 情报「科技」栏目静默坏 3 天 |

CPU 分布【实测】：主进程 199%，其中**两个线程各 100%**，其余 69 线程（CEF 渲染/GPU/网络子进程等）全 0%：

- tid 726491（主线程，comm `qianxun`）：累计 CPU 208949s ≈ 整个运行时长。
- tid 726616（`tokio-rt-worker`）：累计 208952s ≈ 整个运行时长；`voluntary_ctxt_switches=328` vs `nonvoluntary=1886419` —— 纯 CPU 自旋、从不让出。

## 2. Bug ①（已实锤）：`html_to_text` Unicode 小写化索引漂移 → 死循环

### 2.1 定位证据【实测】

- `sudo eu-stack` 两次采样，tid 726616 栈均为：
  `qianxun_lib::intel::digest::run_digest`（body 抓取闭包）→ `intel::extract::extract_body` → `intel::extract::html_to_text`（`String::push_str` / `str` 切片）。
- 日志：`2026-11-14 00:03:05 情报「科技」当日未出刊，补偿出刊` 之后**再无任何「科技」成功/失败记录**；
  `intel/days/2026-11-1{4,5,16}/tech.articles.json` 全部缺失（ai / model-news 齐全）。
  → 卡住的是 **tech 主题 2026-11-14 出刊**的一个正文抽取任务。

### 2.2 根因【实测 + 代码对照】

`src-tauri/src/intel/extract.rs:68-114`：

```rust
let lower = html.to_lowercase();   // L69：lower 与 html 字节长度可能不同！
let bytes = html.as_bytes();       // L75：循环条件与分支判断用 html 的字节
...
// 普通字符分支 L111-113：
let segment_end = lower[i..].find('<').map(|p| i + p).unwrap_or(html.len());
text.push_str(&html[i..segment_end]);
i = segment_end;                   // 若 lower[i]=='<' 而 bytes[i]!='<' → segment_end==i → i 永不前进
```

- Unicode 小写化会**变长**：`İ`（U+0130，UTF-8 2 字节）→ `i` + U+0307（3 字节）。
- 触发页：tech feed 中的 CNN 直播页
  `https://www.cnn.com/2026/11/12/business/live-news/microsoft-global-outage-intl-hnk`
  （6,245,852 字节，含 **8 个 `İ`** → `lower` 比 `html` 长 8 字节/字符）。
- 用 Python 逐行忠实模拟该算法跑此页：**`CYCLE at i=6225679 period 1`** —— 在文档最后一个字符处
  `html[i] != '<'` 但 `lower[i] == '<'`，`find('<')` 返回自身位置，`i` 原地踏步，死循环。
- 对 tech feed 全部 40 个 URL 逐一抓取模拟：**只有 CNN 这一页触发**（其余均线性扫描量 ≈ 页面大小，正常终止）。
- Rust 侧按字节索引同理（每处 İ 漂移 +1 字节）；栈中 `push_str` 空串 + 切片正是该分支形态。

### 2.3 连锁损害【实测 + 代码对照】

1. body 任务卡死 → `run_digest` 永远停在 `body_tasks.join_next().await`（`src-tauri/src/intel/digest.rs:296`）。
2. `DigestRuntime.running` 里的 `"tech"` 永不释放（`digest.rs:60-72` 的 `try_begin/end`；只有任务结束才 `end`，`digest.rs:146-148`）。
3. 之后所有 tech 出刊（跨天哨兵 `scheduler.rs:118-140` → `fetch_topic` → `spawn_digest`，`scheduler.rs:269`）在 `try_begin`（`digest.rs:130`）处**静默返回** → 11-14/15/16 三天科技栏目无刊。
4. 并发信号量 permit（`DIGEST_CONCURRENCY=3`，`digest.rs:275-282`）被永久占用 1 个。
5. 同步死循环跑在 tokio worker 上，无任何超时/取消机制能救它。

### 2.4 修复建议（✅ 已实施，见 §6.1）

- **根治**：不要混用两套索引。改为在原始字节上做 ASCII 大小写不敏感的标签名比较（HTML 标签名本就 ASCII），
  或全程只扫 `lower` 并从 `lower` 输出（牺牲原文大小写），或建立字节偏移映射。
- **防御**：文本分支加 `if segment_end == i { i += 1; }` 之类的进度护栏（注意 UTF-8 边界）。
- **护栏**：`fetch_raw`（`digest.rs:694-710`）对响应体限大小（如 2MiB，`bytes_stream().take(...)`）；
  抽取放 `spawn_blocking` 并加超时；`run_digest` 整体加 watchdog，失败要 `end` 释放 running 标记。
- 回归测试：含 `İ` 的 HTML + 文末 `<` 漂移场景（现有 `extract.rs:148-193` 测试全为 ASCII，测不出）。

## 3. Bug ②（已实锤）：CEF 遗留 GLib work source 致主线程事件泵空转

> 初版（2026-11-16 上午）推断为「X11 Shm DrawableError → 隐藏到托盘触发」。
> ⛔ 已撤回（2026-11-16）：重启后窗口**可见**仍自旋、新实例**无** Shm X error，
> 且与上游 [tauri-apps/tauri#16189](https://github.com/tauri-apps/tauri/issues/16189) 完全吻合
> （该 issue 在 alpha.6/alpha.7 + CEF 154 上被多人复现）。真因见 §3.2，与托盘/X11 错误无关。

### 3.1 证据【实测】

- 主线程 8 次 `eu-stack` 采样：**6 次**在
  `x11::Connection::HasPendingResponses()` ← `ui::XSourceCheck/XSourcePrepare` ← `g_main_context_iteration`
  ← `winit_gtk::event_loop::poll_events_with_timeout` ← `tauri_runtime_cef::CefRuntime::run`；
  另 2 次在 `g_main_context_iteration` 内的 `ppoll`/`clock_gettime`。
- 60 次 `/proc/.../syscall` 快速采样全部 `running`（用户态），syscall 极短 —— 紧循环而非阻塞等待。
- `cef/chrome_debug.log`：`1114/001213 WARNING:ui/gfx/x/connection.cc:59] X error received.
  Request: Shm::PutImageRequest, Error: DrawableError{.sequence=235, .bad_value=12582944, .minor_opcode=3, .major_opcode=130}`
  —— MIT-SHM  PutImage 画到已失效的 drawable（窗口隐藏/销毁后 XWayland 侧 drawable 没了）。
- 日志 `2026-11-14 00:01:04 窗口隐藏到托盘`（上一实例；本实例运行于 Hyprland/XWayland，托盘隐藏路径相同）。

### 3.2 机制（已实锤，上游 tauri#16189）

真因是 CEF 的 `base::MessagePumpGlib` **work source**，不是 X11 源：

- CEF 的 `MessagePumpExternal` 继承 `MessagePumpGlib`（Linux 上 `MessagePumpForUI` 即它）。
  external_message_pump 模式下 `Run` 从不执行，`state_` 恒为 null；但基类构造器仍把
  `work_source_` 挂到 `g_main_context_default()`（优先级 `G_PRIORITY_DEFAULT_IDLE`）。
- `MessagePumpGlib::HandlePrepare` 在 `state_` 为 null 时**每次都要求 0 超时**、`HandleCheck` 恒假
  → 该源永不 dispatch，却让每个阻塞式 `g_main_context_iteration(TRUE)` 立即返回
  → `tauri-winit-gtk4` 泵循环（`event_loop.rs:218-249` `run_app_on_demand` → `poll_events_with_timeout`）紧转，吃满 1 核。
- CEF 的调度实际全走 runtime 自己的 pump GSource（`OnScheduleMessagePumpWork`），这个 work source 无事可做，销毁安全。

本机 gdb 栈与上游一致：`XSourceCheck/HasPendingResponses` 只是每轮 0 超时迭代里被顺带轮询的表象
（X11 源 `recvmsg` 大量 `EAGAIN`），真正让循环不阻塞的是 work source 的 0 超时。
上游用 `LD_PRELOAD` 逐源计数实锤：`base::WorkSourcePrepare` 每轮 `timeout0`、`check_true=0`、`dispatch=0`。

- 归属：上游 `tauri-runtime-cef` / CEF 集成 bug，**与千寻代码、窗口是否隐藏、X11 错误均无关**；
  任何 Linux + tauri-runtime-cef 应用空闲即触发。千寻侧以应用级 workaround 修复（§6.3）。
- 时间账闭环：自旋从启动即有（work source 在 `cef::initialize` 时挂上），与「启动后 ~4 分钟」的旧推断不符，
  旧推断基于 Shm 错误时刻，已随假设一并撤回。

### 3.3 缓解建议（✅ 已被 §6.3 的应用级修复取代）

- ~~重启即恢复~~：重启只能暂时清掉 Bug① 的卡死任务；Bug② 随启动即复发，必须修源。
- ~~避免隐藏到托盘 / 改原生 Wayland~~：已证伪，与触发无关。
- 正解：销毁该 work source（上游补丁思路，千寻在 `setup` 钩子实施，见 §6.3）；
  或升级含修复的 tauri-runtime-cef（上游 issue 仍 open，截至 2026-11-16 无已发布修复版本）。

## 4. 是否合理的判定

**不合理。** 空闲托盘 GUI 的正常水位应接近 0% CPU。此处是：

- 1 核被**确定性死循环**永久占用（算法 bug，与负载无关，debug/release 都会卡，只是 debug 更慢）；
- 1 核被**事件泵空转**永久占用（上游集成 bug，Linux + CEF 空闲即触发，与窗口状态无关）；
- 附带业务损害：科技栏目连续 3 天静默不出刊，且无失败日志（比高 CPU 更隐蔽）。

debug 构建只是放大器，不是原因；机器 20 核 load 3.0 说明对整机影响有限，但不应放任。

## 5. 未闭环项

- ~~Bug② 的精确触发时刻与 xcb 内部 pending 状态~~：已闭环——真因是 work source 0 超时（§3.2），
  自启动即触发，与 xcb pending 无关；旧「X11/托盘」假设已撤回。
- triage 当时选中的 ≤12 篇无日志可查；CNN 是 40 个候选中唯一复现死循环的页面，认定其为触发源是强推断而非日志直接证明。
- 11-14 当天的 CNN 页面内容与今日抓取是否逐字节一致（未存档）；但 `İ` 与算法缺陷均稳定，机制不受影响。
- ~~修复未实施~~：✅ 两 bug 均已修复并重启验证（§6）。
- Bug② 用应用级 workaround（销毁 work source）而非升级 runtime——上游 issue 仍 open，
  待 tauri-runtime-cef 发布含修复版本后应升级并移除 workaround（`cef.rs` 函数文档已注明移除条件）。
- 11-14/15 两天科技栏目缺刊不会自动补回（补偿出刊只补当天）；如需历史回补需另行处理。

## 6. 修复实施记录（2026-11-16，用户授权「自主修复并重启验证」）

### 6.1 代码修复（本地已改，服务器已同步）

- `src-tauri/src/intel/extract.rs` — `html_to_text` 重写为**单串扫描**：
  - 删除 `html.to_lowercase()` 整串副本；标签名用 `to_ascii_lowercase()` + 原始字节比较；
  - 新增 `find_close_tag(bytes, from, name)`：原始字节上 ASCII 不敏感找 `</name`，带标签名边界
    （`</scriptx` 不再误配 `</script`）；
  - 文本分支改 `html[i..].find('<')`——索引单一来源，每轮 i 必然前进，死循环从结构上不可能；
  - 跳过段只对开标签生效（旧代码对闭标签也进跳过分支，属死代码条件掩盖的隐患）。
- `src-tauri/src/intel/digest.rs` — `fetch_raw` 限量读取：新增 `RAW_BODY_LIMIT = 2 MiB`，
  `resp.chunk()` 循环截断（不引入新依赖），`from_utf8_lossy` 兜底半字符截断。
- 回归测试 5 个（extract.rs tests）：`旧算法死循环的最小输入`（`"İ<p>ab</p>"`，旧算法在 i=8 period-1 死循环）、
  `多处变长小写化字符不漂移`（8×İ CNN 形态）、`变长字符与跳过段混排`、`大写闭标签仍能跳过`、`伪闭标签不终止跳过段`。
- 本地门禁：`cargo test intel::` **33 passed / 0 failed**（含全部新回归）。

### 6.2 Bug① 部署与重启验证（2026-11-16 10:55）

- 服务器 `/home/maxu/qianxun-src` 两文件与本地修复前基线逐字节核对一致后，仅同步这两个文件（哈希校验 MATCH）。
- 部署链脚本 `.tmp/probe/server_fix_restart_20261116.py`：增量 `cargo build --features tauri/custom-protocol`
  → 核对旧 PID 726491 cmdline 后 SIGTERM → 以原 `/proc/726491/environ` 快照复刻环境启动新进程
  → 90s 后线程级 CPU 10s 差分 + 日志尾 + CDP 探活。
- 验证结果【实测】：build exit=0（53s）；旧进程退出，新 PID 1759056 @10:55:47；
  **tokio worker 全部 0%**（Bug① 死循环消除）；CDP 正常（Chrome/154.0.8037.98）。
- 业务恢复【实测】：`2026-11-16/tech.articles.json` 重新生成（32982 B），日志 10:55:59
  「情报「科技」当日未出刊，补偿出刊」后 LLM 用量正常滚动——科技栏目恢复出刊。
  （11-14/15 缺刊不自动回补，补偿只补当天，属预期。）
- 但主线程仍 99.8%——Bug② 未解决，进入 §6.3。

### 6.3 Bug② 修复：销毁 CEF 遗留 GLib work source（应用级 workaround）

- 根因定位：gdb 被动抓栈（`XSourceCheck` ← `g_main_context_iteration` ← `poll_events_with_timeout`
  `event_loop.rs:332`）+ 上游 [tauri#16189](https://github.com/tauri-apps/tauri/issues/16189)
  正文/评论实锤（alpha.7 + CEF 154 完全吻合）。⛔ 期间一次 gdb inferior call 调 `XSync` 试验翻车：
  主线程被中断时正持 Xlib display 锁，`XSync` 再抢同锁自死锁致应用冻结，只能重启——
  **教训：禁止用 gdb inferior call 调 Xlib 函数**（主线程可能持锁）。
- 修复（本地 + 服务器同步）：
  - `src-tauri/src/cef.rs` 新增 `destroy_chromium_work_source() -> usize`：枚举默认 GLib 上下文的
    GSource（探针 attach 拿 id 上界 → `g_main_context_find_source_by_id` 逐个查），三条同时满足才销毁——
    ① `prepare` 指针落在 libcef.so 映射区间（读 `/proc/self/maps`）；② 优先级 `G_PRIORITY_DEFAULT_IDLE`；
    ③ 只 poll 单个 fd 且为 pipe（读 `/proc/self/fd/<fd>`）。不依赖 libc/cef crate。
  - `src-tauri/src/lib.rs` `setup` 钩子（主线程、`cef::initialize` 之后）调用，结果走 `logging::log`
    落文件 + stderr（`log` facade 的 env_logger 在本应用未生效，`log::info!` 会丢——实测踩坑，改用项目自有 logging）。
  - `src-tauri/Cargo.toml` linux target 加 `glib = "0.22"`（与传递依赖同代，Cargo.lock 已有，无新编译面）。
- 部署链 `.tmp/probe/server_worksource_fix_v2_20261116.py`：原地改服务器 lib.rs/Cargo.toml
  （服务器基线比本地旧，**不能整文件覆盖**，只插入 workaround 块）→ 增量 build → SIGTERM 旧进程 → 原环境重启 → 验证。
- 验证结果【实测】（新 PID 1774059 @11:20:38）：
  - 日志：`已销毁 Chromium GLib work source x1（tauri#16189 workaround）`——精确命中 1 个源。
  - **主线程 CPU 99.8% → 0.4%**；`voluntary_ctxt_switches +312 / nonvoluntary +0`（从纯自旋变为正常阻塞等待）。
  - 全进程 CPU 0.5%；CDP 正常；`hyprctl` 窗口「千寻」`mapped:1 hidden:0`；
    截图 `.tmp/shots/server_after_fix_20261116.png` 显示 UI 正常渲染、DSH 运行中。
- 移除条件：上游 tauri-runtime-cef 发布含 #16189 修复的版本后，升级并删除本 workaround（`cef.rs` 文档已注明）。

### 6.4 最终状态

两 bug 均修复并验证：主线程 0.4%、tokio worker 0%、全进程 0.5%（修复前 ~199%）；
科技栏目恢复出刊；UI/CDP/窗口正常。服务器当前运行 PID 1774059（debug 构建，原环境复刻）。

## 7. 复现命令附录

```bash
ssh maxu@192.168.20.3
# 线程级 CPU（找各 100% 的两个 tid）
ps -T -p 726491 -o spid,comm,pcpu,time --sort=-pcpu | head
# 抓栈（免密 sudo 可用）
sudo eu-stack -p 726491        # 看 TID 726491 与 tokio worker
# 死循环复现：页面已抓在服务器 /tmp/qxprobe/p09.html（CNN，6.2MB）
# 用 Python 忠实模拟 extract.rs:68-114 的索引逻辑，>len(html) 次迭代即证死循环
# （本次探针输出：CYCLE at i=6225679 period 1；expanding chars: 8 × 'İ'）
# 业务损害核对
ls /home/maxu/qianxun-verify-data/intel/days/2026-11-1{4,5,6}/
grep 科技 /home/maxu/qianxun-verify-data/logs/qianxun.log | tail
```