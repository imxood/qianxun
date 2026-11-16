/** 笔记纯逻辑：标签解析、编辑器选区操作、冲突体判定。无 DOM 依赖，vitest 直测。 */

import type { NoteConflictBody } from './api';

/** 标签输入 → 数组：中西文逗号与空白分隔，去空去重，保留首次出现顺序。 */
export function parseTags(input: string): string[] {
  const seen = new Set<string>();
  for (const raw of input.split(/[,，\s]+/)) {
    const tag = raw.trim();
    if (tag) seen.add(tag);
  }
  return [...seen];
}

export function formatTags(tags: string[]): string {
  return tags.join(', ');
}

export function displayTitle(title: string): string {
  return title.trim() || '无标题';
}

export interface EditResult {
  text: string;
  selStart: number;
  selEnd: number;
}

/** 包裹选区（加粗/斜体/链接）；无选中时插入占位文本并选中它，便于直接覆盖输入。 */
export function wrapSelection(
  text: string,
  selStart: number,
  selEnd: number,
  before: string,
  after: string,
  placeholder: string,
): EditResult {
  const selected = text.slice(selStart, selEnd) || placeholder;
  const next = text.slice(0, selStart) + before + selected + after + text.slice(selEnd);
  const start = selStart + before.length;
  return { text: next, selStart: start, selEnd: start + selected.length };
}

/** 给选区覆盖的整行加前缀（标题/列表）；所有行都已有该前缀时去除（toggle）。 */
export function prefixLines(
  text: string,
  selStart: number,
  selEnd: number,
  prefix: string,
): EditResult {
  const lineStart = text.lastIndexOf('\n', selStart - 1) + 1;
  const nl = text.indexOf('\n', selEnd);
  const lineEnd = nl === -1 ? text.length : nl;
  const block = text.slice(lineStart, lineEnd);
  const lines = block.split('\n');
  const allPrefixed = lines.every((line) => line.startsWith(prefix));
  const changed = lines
    .map((line) => (allPrefixed ? line.slice(prefix.length) : prefix + line))
    .join('\n');
  const next = text.slice(0, lineStart) + changed + text.slice(lineEnd);
  return { text: next, selStart: lineStart, selEnd: lineEnd + changed.length - block.length };
}

/** 光标处插入文本（图片 markdown），光标落在插入内容之后。 */
export function insertText(text: string, pos: number, insertion: string): EditResult {
  const next = text.slice(0, pos) + insertion + text.slice(pos);
  const cursor = pos + insertion.length;
  return { text: next, selStart: cursor, selEnd: cursor };
}

/** 409 响应体类型守卫（ApiError.body 是 unknown）。 */
export function isConflictBody(body: unknown): body is NoteConflictBody {
  return (
    typeof body === 'object' && body !== null && (body as NoteConflictBody).error === 'conflict'
  );
}
