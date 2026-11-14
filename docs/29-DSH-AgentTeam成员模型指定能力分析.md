# DSH AgentTeam / SubAgent：能否为团队成员指定模型

> 调研对象：`E:\develop\dsh-workspace\deepseek-harness`（git remote `deepseek-ai/deepseek-harness`，`package.json` version = **0.2.2-rc.3**）
> 调研日期：2026-11-14
> 触发问题：v0.2.2-rc.2 发布说明「SubAgent 支持具名与多层协作，AgentTeam 可按会话开启，共用成员与任务面板」这一块，是否能为团队成员指定模型？创建队友时能否指定？指定模型的 SubAgent 能否转成团队成员？

## 0. 一句话结论

| 问题 | v0.2.2-rc.3 源码（本次分析对象） | 当前正在跑的运行时（0.2.2-alpha.3） |
| --- | --- | --- |
| 能否为团队成员指定模型 | **能**，但入口是 `subagent` 工具的调用参数，不是 Team 配置；需同时满足 3 道闸门 | **不能**。`spawn_teammate` 没有模型参数，队友模型恒等于 Lead 的模型 |
| 创建队友时能否指定 | **能**，一次调用同时给 `name` + `provider`/`model`/`reasoning_effort` | 不能，队友模型 = Lead 模型 |
| 指定模型的 SubAgent 能否转成团队成员 | **无需转**：rc.3 里「队员 = 具名子代理」，带 `name` 建出来即是成员 | **不能**：名册只登记 `spawn_teammate` 建的成员，普通 subagent 子节点被显式排除在 Team 之外 |

**最重要的前提**：用户当前运行的 DSH 运行时（`C:\Users\maxu\.qianxun\dsh-runtime`，npm 包版本 `0.2.2-alpha.3`）与所分析的 rc.3 源码**不是同一套 Team 设计**。前者是「名册制」（roster，有 `spawn_teammate`、成员有 id/name/phase），后者是「子代理制」（成员即具名 subagent，无 `spawn_teammate`）。两套结论不可混用。

## 1. 发布说明原文核实

仓库内**不存在** release notes 文件（`website/` 无发布说明页，全仓 `.md` grep 「AgentTeam」无命中）。原句取自 GitHub Releases API：

- <https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.2.2-rc.2> → 新增功能含「SubAgent 支持具名与多层协作，AgentTeam 可按会话开启，共用成员与任务面板。@Dudu-0223, @Yifffan」；同版本其他变更含「AgentTeam 改用统一的具名子代理，中断工具默认关闭；自定义插件与 SDK 集成需迁移」「SDK 可通过配置为新会话默认开启团队协作，恢复已有会话时保留原选择」。
- <https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.2.2-rc.3> → 仅新增「DeepSeek 会话导入」插件 + 修复 Windows 桌面版自动更新。
- 注意 tag 名带前缀 `dsh-`（`v0.2.2-rc.2` 这个 tag 404）。

逐句对码：

| 发布说明说法 | rc.3 代码落点 | 判定 |
| --- | --- | --- |
| SubAgent 支持具名 | `packages/subagent/tool-subagent/src/index.ts:230-234` 的 `name` 参数（小写字母/数字/连字符，≤32，`lead` 保留，省略则 `agent-1`…） | 成立 |
| 多层协作 | `packages/subagent/subagent/src/index.ts:196` `resolveMaxDepth`（Host 默认 maxDepth=1，需显式放宽才有多层）；`packages/subagent/subagent/src/depth.ts:29-37` `delegationDepth` 单调持久化 | 成立但受深度限制 |
| AgentTeam 可按会话开启 | `packages/team/agent-team/src/index.ts:94-97` `isEnabled`（读根 Session 投影 `agentTeam.enabled`）、`:111-118` `setEnabled`（仅根可调，写 `team/mode` 事件）；`packages/team/agent-team/src/projection.ts:104-109` 折叠 `team/mode` | 成立 |
| 共用成员与任务面板 | 成员来自既有 subagent catalog（`packages/team/agent-team/src/projection.ts:201-205` 注释：「Current subagents are supplied separately by the existing `subagentCatalog` projection」）；面板由 `packages/client/ui-agent-team/` 提供 | 成立 |

## 2. rc.3 的 Team 侧：没有「成员」实体，更没有成员级模型

- Team 服务只有任务板与开关，方法集合就 6 个：`isEnabled` / `setEnabled` / `createTask` / `getTask` / `listTasks` / `updateTask`（`packages/team/agent-team/src/index.ts:94-161`）。
- 已删除的旧配置键会直接抛错：`REMOVED_CONFIG_KEYS = ['maxMembers','maxMessageBytes','disposalTimeoutMs']` → `agent-team: ${key} is no longer supported; teammates are subagents, so subagent limits and inbox delivery apply`（`packages/team/agent-team/src/index.ts:34-35, 62-69`）。同理 `tool-agent-team` 拒绝 `interrupt`/`freshProvider`/`forkProvider` → `tool-agent-team: ${key} is no longer supported; create teammates with a subagent tool`（`packages/team/tool-agent-team/src/index.ts:24, 97`）。
- `TeamMemberSnapshot` 里的 `provider` / `context` 字段被标注为「Historical roster value written by earlier Team builds」，不参与投影与权限（`packages/team/agent-team/src/types.ts:50-58`；`docs/subsystems/agent-team.zh.md:9, 82`）。`TeamTaskSnapshot` 也没有 model/provider 字段（`docs/subsystems/agent-team.zh.md:58-71`）。
- 全包 grep `model|provider` 在 `packages/team/**` 只命中测试里的 `agentOptions: { provider: 'mock', model: 'mock' }` 与工具解析上下文字段（`packages/team/tool-agent-team/tests/tool-team.spec.ts:104,153,954`），**无任何成员模型配置**。
- 旧 `spawn_teammate` 在 rc.3 全仓无实现，仅出现在 `docs/upgrade-guide/v0.2.1-rc.2/agent-team-subagents/guide.zh.md:14,27`（明确「移除 `spawn_teammate` 以及 Team 作用域的 `send_message`/`list_agents`/`interrupt_agent`」）与客户端 UI/快照测试中。Lead 工具集断言：`packages/team/tool-agent-team/tests/tool-team.spec.ts:280`（不含 `spawn_teammate`）、`:282`（含 `send_message`/`list_agents`/`interrupt_agent`/`wait_agent`）。

> 结论：rc.3 里「团队成员 = 具名 subagent」，Team 只提供共享任务板 + 按会话开关；成员→模型的映射表根本不存在。

## 3. 「为成员指定模型」的真实落点：subagent 工具的模型选择

### 3.1 三道闸门（全部默认关）

1. **工具实例层**：`modelSelection` 默认 false、`modelDiscovery` 默认 false（`packages/subagent/tool-subagent/src/index.ts:86-87`）。只有开启后，工具参数才追加 `provider` / `model` / `reasoning_effort`（`:247-260`）。
   - 开启的组合：**仅 Web/Desktop preset** —— `packages/bundle/web-app/presets/standard.patch.yml:104-105`、`presets/ptc.patch.yml:96-102`、`presets/cordis.patch.yml:95-101`。
   - 未开启：CLI/TUI base 层 `packages/bundle/base/cordis.patch.yml:391-395`（只有 `provider: spawn` / `toolName: subagent`）。
   - `subagent_fork` 实例刻意不开（`packages/bundle/base/cordis.patch.yml:397-400` 注释：「Fork omits model-selection arguments for KV Cache reuse」）→ **fork 出来的成员只能用父模型**。
2. **Session 策略层**（Host 设置）：插件 `subagent-model-selection-settings`，`enabled` 默认 false、`allowedModels` 默认 []（`packages/subagent/tool-subagent/src/model-selection-settings.ts:45-48`）；在 `agent/created` 时采样并写入新顶层 Session 的 `subagent/model-selection-policy` 事件（`:57-74`），子 Session 继承父策略（`:63-66`），**改设置只影响新会话**；enabled 但列表为空会抛 `enabled subagent model selection requires at least one allowed model`（`:82-90`）。UI 在「设置 → 模型选择」卡片，文案「允许 Agent 为子智能体选择模型」（`packages/client/ui-settings-subagent/src/client/locales.ts:86-99`）。挂载点 `packages/bundle/web-app/cordis.patch.yml:56-59`（base/CLI 无此插件）。
3. **provider 能力**：只有声明 `agentOptions` 能力的 provider 能换路由，否则插件挂载即失败（`packages/subagent/tool-subagent/src/index.ts:181-185`；`packages/subagent/subagent/src/index.ts:580-599`）。能力表：`subagent-spawn-in-process/src/index.ts:39-46` ✅；`subagent-fork-in-process/src/index.ts:61-68` agentOptions✅ preset❌；`subagent-dsh-sdk/src/index.ts:100-103` 仅 agentOptions✅；`subagent-acp/src/index.ts:80-88`、`subagent-claude-code/src/index.ts:73-75`、`subagent-codex/src/index.ts:63-65` ❌（这三类后端开了 modelSelection 会直接挂载失败，见 `packages/subagent/tool-subagent/README.md:77`）。

### 3.2 运行时强校验

`packages/subagent/tool-subagent/src/model-selection.ts`：

- `:113-116` 未开工具开关 → `MODEL_SELECTION_DISABLED`。
- `:120-124` `provider` 与 `model` 必须成对提供，否则 `ToolArgsError`。
- `:143-157` `assertAllowedModelSelection`：**Session 没有记录 policy 时，只允许显式选择与父完全相同的路由**，否则抛 `MODEL_ROUTE_NOT_ALLOWED`（原文：`child LLM route "p/m" is not allowed for this Session; without a recorded model-selection policy, explicit selection is limited to the parent route`）。
- `:180-199` `preflightChildLlmRoute`：换路由时若未给 `reasoning_effort` 则不继承父 effort。

### 3.3 模型绑定时机

- 路由优先级：**显式请求 > 继承父路由**（`packages/subagent/subagent/src/child-agent.ts:98-119`；`:116-117` 换模型且未给 effort → 删除 reasoningEffort）。
- 父路由来源：`child-agent.ts:68-85`（优先 `parent.session.requestHeader()?.config`）。
- 模型是**创建时一次性写进 child 的 agentOptions**，之后没有「改成员模型」的 API —— 名字不绑定模型，模型也不绑名字（`packages/subagent/subagent/src/names.ts:13-16, 78-112`；成员标识是路径如 `lead/reviewer`）。

## 4. 逐问回答（rc.3）

### Q1：现在是否有办法为团队成员指定模型？

**有，但只有一条路：在创建那个成员的 `subagent` 调用里带 `provider`/`model`（可选 `reasoning_effort`）。**

前置条件全部满足才生效：Web/Desktop 组合（CLI 不行）+ 用户在设置里开启「允许 Agent 为子智能体选择模型」并填入允许的路由清单 + 该 provider 支持 `agentOptions`。

不满足时的表现分三种：
- 工具实例没开 `modelSelection` → 模型参数根本不在工具 schema 里，模型无法下发；
- 开了但 Session 没有 policy → 只能显式重复父的路由，给别的路由会抛 `MODEL_ROUTE_NOT_ALLOWED`；
- provider 不支持 `agentOptions` → 插件挂载失败（acp/codex/claude-code 后端）。

Team 侧本身没有任何「成员 → 模型」配置面（无 roster、无 per-member model 字段、无 UI）。

### Q2：创建队友时是否可以指定？

**rc.3 里「创建队友」就是「创建具名 subagent」**（`spawn_teammate` 已被移除）。所以可以一次调用同时完成命名与选路由：

```
subagent({
  name: 'reviewer',            // 小写字母/数字/连字符，≤32，兄弟间唯一；lead 保留
  description: '审查实现',
  prompt: '...',
  provider: 'zai-coding-cn',   // 与 model 成对
  model: 'glm-4.6',
  reasoning_effort: 'high'     // 可选；不给则用该模型默认，不继承父 effort
})
```

参数出处：`packages/subagent/tool-subagent/src/index.ts:230-234`（name）、`:247-260`（路由三参）、`:326`（显式选择经 `requestedAgentOptions` 合并）、`:330-337`（`ctx.subagents.startActivation({provider, label, name, ...})`）。

### Q3：指定模型的 SubAgent 可以转成团队成员吗？

**rc.3：不需要「转」这一步 —— 队员就是具名子代理。**

- 用 `subagent` 带 `name` 建出来的子代理，直接就是共享成员面板里的成员（成员由 subagent catalog 提供，`packages/team/agent-team/src/projection.ts:201-205`）。
- 团队任务的 `owner` 就是用 subagent 名字解析的：`ctx.subagents.resolveName(caller, args.owner, exec.signal)`（`packages/team/tool-agent-team/src/index.ts:170, 230`）；提示文案要求用 `subagent`/`subagent_fork`/`list_agents` 返回的名字作为 owner（`:31`）。
- `list_agents` 列出整棵子代理树，后代名是相对根的路径（如 `reviewer/checker`）（`packages/subagent/tool-subagent-control/src/list-agents.ts:47-56, 85-92`）。
- 前提：Team 模式要在根 Session 打开（`agentTeam.enabled`），四个任务工具才可见（`packages/team/tool-agent-team/src/index.ts:102-111, 117-234`）；成员树浏览本身由 subagent 导航负责。
- 反过来不成立：**已存在但没设 `name` 的 subagent 也能被 `resolveName` 解析到路径名**，只是显示为 `agent-1` 之类；想要「好认的队员」就在创建时给 `name`。

**（当前运行时 0.2.2-alpha.3 不成立）**：那边是名册制 —— 名册只在 `spawnTeammate` 时登记（`.../dsh-experimental-agent-team/lib/index.js:1007-1046`），且 `tryMembership` 对 provider-owned 的普通 subagent 子节点直接返回 `undefined`（同文件 `:887, 896`），即普通 subagent **不是** Team 成员，二者不可互换。

## 5. 当前运行时（0.2.2-alpha.3）的对照事实

| 项 | 事实 | 出处 |
| --- | --- | --- |
| 队友创建工具 | `spawn_teammate(name, description, prompt, context)`，`context` 取 `fresh|fork`，**无模型参数** | `.../dsh-experimental-tool-agent-team/lib/index.js:250-290` |
| 队友模型来源 | `const model = live?.options.model ?? root.options.model`（成员视图）/ `...live?.options.model`（成员行）→ **继承 Lead** | `.../dsh-experimental-agent-team/lib/index.js:925, 1161` |
| 建队友时传了什么 | `ctx.subagents.startActivation({ delivery:'parent', childId, provider: request.provider, request:{ prompt, parent: root } })`——**不传 agentOptions** | 同上 `:1035-1045` |
| 普通 subagent 是不是成员 | `tryMembership` 对 provider-owned 子节点返回 `undefined` → 不是成员 | 同上 `:873-905` |
| `subagent` 工具能否选模型 | 能（该运行时的 web-app preset 已开 `modelSelection: true, modelDiscovery: true`） | `.../dsh-web-app/presets/standard.patch.yml:99-100` |
| 运行时可用模型清单 | 本会话实测 `list_subagent_models` → `zai-coding-cn / zai-coding-cn` | 实测 |
| 运行时版本 | npm `@deepseek-ai/dsh*` 全部为 `0.2.2-alpha.3` | 实测（`C:\Users\maxu\.qianxun\dsh-runtime\node_modules\.pnpm`） |

## 6. 给用户的落地建议

1. **想在 rc.3 上给不同队友不同模型**：把 `tool-subagent` 实例的 `modelSelection: true` + `modelDiscovery: true` 打开（Web/Desktop preset 默认已开；CLI 需自写 patch），然后在「设置 → 模型选择」里打开「允许 Agent 为子智能体选择模型」并列出允许的 `provider/model`；**注意只对新建会话生效**。
2. **想要「按角色固定模型」**：没有成员级模型配置项，只能靠「模型自己记得这个角色用哪个路由」+ 授权清单约束，或用不同 agent preset / 不同 provider 实例做隐式分流。
3. **fork 出来的成员必然同模型**（`subagent_fork` 刻意不带模型参数，为 KV Cache 复用）。
4. **ACP / Codex / Claude Code 后端不要开 modelSelection**（provider 不支持 `agentOptions`，插件会挂载失败）。
5. **若指望运行时的 `spawn_teammate` 支持指定模型**：当前 0.2.2-alpha.3 不支持，队友恒定继承 Lead 模型；要换模型只能改用 `subagent` 并接受它不是 Team 成员（名册制下无法登记），或等运行时对齐 rc.3 的「子代理制」设计。

## 7. 未闭环项

- GitHub Release body 只能通过 Releases API 取（仓库内无 release notes 文件；本地 `gh` CLI 未安装）。
- `docs/upgrade-guide/v0.2.2-rc.2/` 13 条指南均无 subagent/team/成员模型条目；rc.2 的 Team 改动其实记录在更早的 `docs/upgrade-guide/v0.2.1-rc.2/agent-team-subagents/guide.zh.md`（`spawn_teammate` 移除）与 `v0.2.1-rc.2/session-team-mode/guide.zh.md`（按会话开关）。
- rc.3 与 alpha.3 两套 Team 设计为何并存（版本号 `alpha.3` 早于 `rc.3` 却保留了 `spawn_teammate`）未在仓库中找到解释，疑为不同发布分支/命名线；本报告按「两套独立设计」处理，未做合并推断。
