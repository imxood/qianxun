/**
 * qx-superpowers —— 千寻内置 Superpowers 技能集（DSH Host 插件）。
 *
 * 由千寻外壳部署到 `<DSH_HOME>/profiles/web/node_modules/qx-superpowers/`，
 * 经 profile 的 cordis.patch.yml 插入根条目装配。零第三方依赖。
 *
 * 职责只有一件：把上游 superpowers 的 **bootstrap** 注入每个会话。
 * 上游靠 Claude Code 的 SessionStart hook 注入这段引导；DSH 没有同类钩子，
 * 所以这里用 Shape B（进程内插件 + 动态上下文）替代：
 * `ctx.systemPrompt.context(...)` 把一段文本物化成「user 角色的持久快照」，
 * 会话开始时进入模型上下文，之后不再重复（快照不变就不重记）。
 *
 * 技能本身由同一 patch 行挂载的第二个 `dsh-skill-filesystem` 实例暴露
 * （providerName: superpowers），本插件不碰技能目录。
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

export const name = "qx-superpowers";

export const inject = ["systemPrompt"];

/** 上下文位置：排在 DSH 核心上下文（100/110/115/120/200/210）之前。 */
const CONTEXT_ORDER = 50;

/** 引导段名（唯一；重复注册会抛错）。 */
const CONTEXT_NAME = "superpowers-bootstrap";

/** 上游的引导包裹标签（与 hooks/session-start 保持一致，用下划线版）。 */
const TAG_OPEN = "<EXTREMELY_IMPORTANT>";
const TAG_CLOSE = "</EXTREMELY_IMPORTANT>";

/** 插件根目录（本文件位于 <root>/dsh/index.js）。 */
const PLUGIN_ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");

/** 上游技能正文（剥掉 YAML frontmatter）。 */
const SKILL_PATH = join(PLUGIN_ROOT, "skills", "using-superpowers", "SKILL.md");

/** 本宿主（DSH）的工具映射：技能正文里的工具名 → DSH 真实工具名。 */
const MAPPING_PATH = join(
  PLUGIN_ROOT,
  "skills",
  "using-superpowers",
  "references",
  "dsh-tools.md",
);

/**
 * 剥掉 YAML frontmatter（`---` 起始块）。上游 Shape B 指南要求注入的正文
 * 不带 frontmatter —— 那是技能加载器的元数据，不是给模型读的散文。
 */
function stripFrontmatter(text) {
  const match = /^﻿?---\r?\n([\s\S]*?)\r?\n---\r?\n?/.exec(text);
  return match ? text.slice(match[0].length) : text;
}

function readText(path) {
  return readFileSync(path, "utf8").replace(/\r\n/g, "\n");
}

/**
 * 组装引导正文：短前言（说明已加载、勿重复加载、其余技能用 skill 工具）
 * + 剥壳后的 using-superpowers 正文 + 本宿主工具映射。
 */
function buildBootstrap() {
  const skill = stripFrontmatter(readText(SKILL_PATH)).trim();
  const mapping = readText(MAPPING_PATH).trim();
  return [
    TAG_OPEN,
    "You have superpowers.",
    "",
    "**Below is the full content of your 'using-superpowers' skill - your introduction to",
    "using skills. It is already loaded: do not load it again. For all other skills, use",
    "the 'skill' tool with the skill's exact name (bare names, e.g. `brainstorming`).**",
    "",
    skill,
    "",
    "---",
    "",
    "## Tool mapping for this harness (DeepSeek Harness)",
    "",
    mapping,
    "",
    TAG_CLOSE,
  ].join("\n");
}

/**
 * 注册引导上下文。
 * @param ctx - DSH 插件上下文（提供 systemPrompt 服务）。
 * @param config - 插件配置：`enabled`（默认 true）可关掉引导，技能目录仍在。
 */
export function apply(ctx, config = {}) {
  if (config.enabled === false) return;
  let bootstrap;
  try {
    bootstrap = buildBootstrap();
  } catch (cause) {
    console.error(`[qx-superpowers] bootstrap 构建失败：${cause?.message ?? cause}`);
    return;
  }
  ctx.effect(() => {
    try {
      ctx.systemPrompt.context({
        name: CONTEXT_NAME,
        order: CONTEXT_ORDER,
        text: bootstrap,
        interpolate: false,
        required: true,
      });
    } catch (cause) {
      console.error(`[qx-superpowers] bootstrap 注册失败：${cause?.message ?? cause}`);
    }
  }, "qx-superpowers.bootstrap()");
}
