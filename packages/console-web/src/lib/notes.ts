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

// ---- B4：文件夹树 / 置顶 / 图片引用（契约1/5/7） ----

/** 文件夹路径归一：去首尾空白与 '/'，折叠重复 '/'；'' = 根。 */
export function normalizeFolder(input: string): string {
  return input
    .trim()
    .split('/')
    .map((part) => part.trim())
    .filter(Boolean)
    .join('/');
}

export interface FolderNode {
  name: string;
  /** 完整路径（服务端 folder 字段口径）。 */
  path: string;
  children: FolderNode[];
}

/** 文件夹路径集合 → 树：按 '/' 分层，同级按名称排序，去重。 */
export function buildFolderTree(folders: string[]): FolderNode[] {
  const roots: FolderNode[] = [];
  const index = new Map<string, FolderNode>();
  for (const raw of folders) {
    const path = normalizeFolder(raw);
    if (!path) continue;
    const parts = path.split('/');
    let prefix = '';
    let siblings = roots;
    for (const name of parts) {
      prefix = prefix ? `${prefix}/${name}` : name;
      let node = index.get(prefix);
      if (!node) {
        node = { name, path: prefix, children: [] };
        index.set(prefix, node);
        siblings.push(node);
      }
      siblings = node.children;
    }
  }
  const sort = (nodes: FolderNode[]) => {
    nodes.sort((a, b) => a.name.localeCompare(b.name));
    for (const node of nodes) sort(node.children);
  };
  sort(roots);
  return roots;
}

/** 文件夹重命名/移动（契约7：改 folder 字段后正常 PUT，无专用端点）。
 *  from 及其子文件夹换到 to 前缀下；to='' 即移到根。无关路径原样返回。 */
export function moveFolder(folder: string, from: string, to: string): string {
  const source = normalizeFolder(from);
  const target = normalizeFolder(to);
  const current = normalizeFolder(folder);
  if (!source || current === target) return current;
  if (current === source) return target;
  if (current.startsWith(`${source}/`)) {
    const rest = current.slice(source.length + 1);
    return target ? `${target}/${rest}` : rest;
  }
  return current;
}

/** 正文图片引用（契约5）：存储口径 qx-blob:<sha256>，跨端一致。 */
export function blobRef(sha256: string): string {
  return `qx-blob:${sha256}`;
}

/** 预览渲染前把 qx-blob:<64位小写hex> 解析为 console blob URL；
 *  只改渲染输入，不改存储正文；非法引用原样保留。 */
export function resolveBlobRefs(body: string): string {
  return body.replace(/qx-blob:([0-9a-f]{64})/g, '/console/api/blobs/$1');
}
