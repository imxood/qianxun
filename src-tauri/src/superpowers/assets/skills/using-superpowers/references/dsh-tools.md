# Tool mapping — DeepSeek Harness (DSH)

This harness is **DeepSeek Harness (DSH)**, the agent runtime embedded in Qianxun (千寻),
running on Windows with PowerShell as the shell. Superpowers' own instructions were written
for Claude Code; this file is the authoritative translation of every tool name they mention
into a tool that actually exists in this harness.

Two global rules:

- **Skill names are bare.** There is no `superpowers:` namespace. Load `brainstorming`,
  `writing-plans`, `systematic-debugging`, … — never `superpowers:brainstorming`.
- **Skills are invoked with the `skill` tool**, one call per skill, by exact name. The
  returned block carries that skill's base directory, so relative paths inside a skill
  (`references/…`, `scripts/…`, `templates/…`) resolve from there. Read them with `read`.

## Files

| Superpowers instruction | DSH tool | Arguments that matter |
|---|---|---|
| read a file | `read` | `file_path`; optional `offset` + `limit` for line ranges |
| create / overwrite a file | `write` | `file_path`, `content` |
| edit a file (targeted change) | `edit` | `file_path`, `old_string`, `new_string` (must match exactly once) |
| delete a file | `pwsh` | no dedicated delete tool: `Remove-Item` / `rm` |
| list a directory | `pwsh` | `Get-ChildItem` / `ls` |

## Search

| Superpowers instruction | DSH tool | Arguments that matter |
|---|---|---|
| find files by name / path pattern | `glob` | `pattern` (e.g. `**/*.ts`), optional `path` |
| search file contents | `grep` | `pattern` (regex), optional `path`, optional `include` (glob filter) |

## Running commands

| Superpowers instruction | DSH tool | Notes |
|---|---|---|
| run a shell command | `pwsh` | PowerShell. `command` holds the script; `workdir` sets the cwd; `description` is a one-line summary of what it does. |

`pwsh` is the only shell tool here: there is no separate `Bash` tool. Long-running commands
should be started with `run_in_background: true` and collected later with `job_output`
(without `wait`); a command that finishes inside one turn can just be awaited.

## Web

| Superpowers instruction | DSH tool | Notes |
|---|---|---|
| fetch one URL | `web_fetch` | Returns the page as decoded text. |
| search the web | `web_search` | `queries` is a list of one or more search strings. |
| read a page as Markdown | `read_page` | Best for articles and docs; optional `query` focuses the extraction. |
| search X / Twitter posts | `x_search` | Only for social posts; `query` + optional `max_results`. |

## Skills

| Superpowers instruction | DSH tool | Notes |
|---|---|---|
| invoke a skill (`Skill` tool) | `skill` | `name` is the exact skill name. Returns the skill body plus its base directory. |

Use the `skill` tool **before** acting on anything a skill covers — including before
answering a clarifying question. The `using-superpowers` skill itself is already loaded
(see the bootstrap); do not load it again.

## Todos / task lists

| Superpowers instruction | DSH tool | Notes |
|---|---|---|
| create or update the task list (`TodoWrite`) | `todo_write` | `todos` is the **complete** list: every item with `content` and `status` (`pending` / `in_progress` / `completed`). Each call replaces the list, so always resend all items. |

## Dispatching subagents

| Superpowers instruction | DSH tool | Notes |
|---|---|---|
| dispatch one subagent (`Task`) | `subagent` | `description` (what it should do), `prompt` (the full task), optional `name`, `cwd`, `provider`, `model`, `reasoning_effort`. The result comes back as the subagent's final answer. |
| dispatch many subagents at once | `workflow` | Runs a JavaScript orchestration script that fans out to many subagents, optionally with structured (schema-validated) results. Use it for genuinely parallel work, not for one or two tasks. |

Two differences from Claude Code matter for the dispatching skills:

1. **There is no per-call agent-type argument.** The subagent inherits the session's agent
   preset (the persona/tooling of the current session). Pick the preset in the session's
   agent-preset menu before dispatching if a different personality is needed.
2. **Explicit model routing is allow-listed.** `provider` / `model` / `reasoning_effort`
   only work for routes the session allows (Plugins → subagent model selection). Omit
   them to inherit the session's route.

A subagent that was dispatched for one specific task should **ignore** the
`using-superpowers` skill — the `<SUBAGENT-STOP>` marker at the top of that skill covers
this, and it applies here as well.

## Worktrees, goals, questions

| Superpowers instruction | DSH tool | Notes |
|---|---|---|
| create a git worktree for parallel work | `create_worktree` | `name` (a few lowercase words joined by hyphens) and optionally `from` (branch/commit/tag). The session's working directory moves into the new worktree. |
| track a long-running objective | `create_goal`, `get_goal`, `update_goal` | `create_goal` takes an `objective`; `update_goal` takes `goal_id` + `revision` + `action` (`edit` / `pause` / `resume` / `complete`). |
| ask the user structured questions | `ask_user_question` | `questions` entries carry `question`, optional `header`, `options`, `multi_select`. |
| keep the user informed during a long task | `todo_write` + plain progress notes | No separate progress tool exists. |

## Notes for this harness (千寻 / Qianxun)

- The host shell is PowerShell on Windows. Quoting and escaping bite: prefer single
  quotes, and avoid `python -c` style one-liners — pipe a here-string into
  `python -X utf8 -` instead.
- MCP tools are exposed with a `mcp__<server>__<tool>` prefix
  (`mcp__playwright__*`, `mcp__easyeda-mcp-pro__*`, `mcp__lceda__*`); they are optional
  extras, not part of the superpowers workflows.
- The host's `AGENTS.md` (千寻 global rules) takes precedence over any skill, and direct
  user instructions take precedence over both.
