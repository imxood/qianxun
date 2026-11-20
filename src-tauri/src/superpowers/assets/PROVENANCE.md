# Provenance — vendored Superpowers skills

本目录下的 `skills/` 是上游 [obra/superpowers](https://github.com/obra/superpowers.git) 的
**vendored 副本**（浅克隆来源：`E:\tests\test_dsh\.tmp\probe\superpowers`）。

| 项 | 值 |
|---|---|
| 上游仓库 | https://github.com/obra/superpowers.git |
| 上游 commit | `22f0b463e7a5e579904dd6211a520321035526f7` |
| 许可证 | MIT（原文见 `LICENSE-superpowers`） |
| 上游文件数 | 80（`skills/**`，435,129 B） |
| 上游树指纹 | `sha256:2c2de6f4766d27a023dbfd48536fb3ed6358b3381ef3678f23e5e4e89cb2443e` |

树指纹 = 对「相对路径 + 文件 sha256」按路径排序后逐行拼接，再取 sha256。
复核脚本：`.tmp/probe/verify_superpowers_vendor.py`（每次升级上游后重跑）。

## 相对上游的改动

只有一处，且是**新增**（不修改、不删除任何上游文件）：

| 文件 | 说明 |
|---|---|
| `skills/using-superpowers/references/dsh-tools.md` | 本宿主（DeepSeek Harness / DSH）的工具映射：把 superpowers 正文里出现的工具名（`Read` / `Write` / `Edit` / `Bash` / `Glob` / `Grep` / `WebFetch` / `WebSearch` / `Task` / `TodoWrite` / `Skill` …）映射到 DSH 的真实工具名（`read` / `write` / `edit` / `pwsh` / `glob` / `grep` / `web_fetch` / `web_search` / `subagent` / `todo_write` / `skill` …）。上游指南 `docs/porting-to-a-new-harness.md` 要求每个 harness 各自维护一份工具映射；上游自带 `claude-code-tools.md` / `codex-tools.md` / `pi-tools.md` / `hermes-tools.md` / `muse-tools.md` / `antigravity-tools.md` 即同例。 |

上游 `SKILL.md` 全部保持字节不变 —— 包括 `using-superpowers/SKILL.md` 的
「Platform Adaptation」小节（上游指南允许在那里加一行指针，但本集成已把工具映射
**内联**进 bootstrap，无需再让模型二次读取，故不改上游字节以保持指纹可核）。

## 为什么需要 bootstrap

上游靠 Claude Code 的 **SessionStart hook**（`hooks/hooks.json` → `hooks/session-start`）
把 `using-superpowers` 全文注入每个会话。DSH 没有同类钩子，于是由宿主插件
`qx-superpowers` 用 `ctx.systemPrompt.context(...)` 物化成 **user 角色的持久快照**
（上游指南里的 Shape B）。没有这一步，技能只是磁盘上的死文件 —— 上游
`docs/porting-to-a-new-harness.md` 明确写了这一点。

## 升级上游

1. 更新浅克隆到目标 commit，重新拷贝 `skills/**`（保留 `dsh-tools.md`）。
2. 重跑 `.tmp/probe/verify_superpowers_vendor.py` 更新本文档的树指纹。
3. `cargo build -p qianxun` → 千寻启动时按内容指纹自愈重部署到 profile。
