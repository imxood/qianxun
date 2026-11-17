/**
 * B4 契约⑤：文件夹树纯函数（由笔记 folder 字段聚合，无独立存储）。
 * 新建/重命名/移动文件夹 = 改笔记 folder 后正常 save+sync。
 */
import type { NoteMeta } from '../ipc/contract';

export interface FolderNode {
  /** 归一化全路径（正斜杠）；根节点为 ''。 */
  path: string;
  /** 本层显示名（末段）；根节点为 ''。 */
  name: string;
  children: FolderNode[];
  /** 直属本层的笔记数（不含子文件夹）。 */
  count: number;
  /** 子树笔记总数（含直属）。 */
  total: number;
}

/** 与 Rust normalize_folder 同口径：分段去空白/空段/./..，正斜杠连接。 */
export function normalizeFolder(input: string): string {
  return input
    .split(/[/\\]/)
    .map((seg) => seg.trim())
    .filter((seg) => seg.length > 0 && seg !== '.' && seg !== '..')
    .join('/');
}

type FolderSource = Pick<NoteMeta, 'folder'>;

/**
 * 聚合文件夹树。extraFolders：会话级空文件夹（尚无笔记落点，仅本次会话显示；
 * 文件夹本身不独立持久化——由笔记 folder 字段承载）。
 */
export function buildFolderTree(
  notes: FolderSource[],
  extraFolders: string[] = [],
): FolderNode {
  const root: FolderNode = { path: '', name: '', children: [], count: 0, total: 0 };
  const byPath = new Map<string, FolderNode>([['', root]]);
  const ensure = (raw: string): FolderNode => {
    const path = normalizeFolder(raw);
    const hit = byPath.get(path);
    if (hit) return hit;
    const idx = path.lastIndexOf('/');
    const parent = ensure(idx === -1 ? '' : path.slice(0, idx));
    const node: FolderNode = {
      path,
      name: idx === -1 ? path : path.slice(idx + 1),
      children: [],
      count: 0,
      total: 0,
    };
    parent.children.push(node);
    byPath.set(path, node);
    return node;
  };
  for (const folder of extraFolders) ensure(folder);
  for (const note of notes) ensure(note.folder ?? '').count += 1;
  const finalize = (node: FolderNode): number => {
    node.children.sort((a, b) => a.name.localeCompare(b.name, 'zh'));
    node.total = node.count + node.children.reduce((sum, child) => sum + finalize(child), 0);
    return node.total;
  };
  finalize(root);
  return root;
}

/** 文件夹过滤：'' = 全部；否则含子文件夹（前缀匹配）。 */
export function filterByFolder<T extends FolderSource>(notes: T[], folder: string): T[] {
  const target = normalizeFolder(folder);
  if (!target) return notes;
  return notes.filter((note) => {
    const f = normalizeFolder(note.folder ?? '');
    return f === target || f.startsWith(`${target}/`);
  });
}

/** 重命名/移动文件夹 → 受影响笔记的 folder 改写映射（纯函数，不落盘）。 */
export function renameFolderMap(
  notes: Pick<NoteMeta, 'path' | 'folder'>[],
  from: string,
  to: string,
): { path: string; folder: string }[] {
  const src = normalizeFolder(from);
  const dst = normalizeFolder(to);
  if (!src || src === dst) return [];
  const out: { path: string; folder: string }[] = [];
  for (const note of notes) {
    const f = normalizeFolder(note.folder ?? '');
    if (f === src) out.push({ path: note.path, folder: dst });
    else if (f.startsWith(`${src}/`)) out.push({ path: note.path, folder: dst + f.slice(src.length) });
  }
  return out;
}

/** 删除文件夹 → 子树笔记全部移到父层（展平；根文件夹删除即移到根）。 */
export function deleteFolderMap(
  notes: Pick<NoteMeta, 'path' | 'folder'>[],
  folder: string,
): { path: string; folder: string }[] {
  const src = normalizeFolder(folder);
  if (!src) return [];
  const idx = src.lastIndexOf('/');
  const parent = idx === -1 ? '' : src.slice(0, idx);
  return notes
    .filter((note) => {
      const f = normalizeFolder(note.folder ?? '');
      return f === src || f.startsWith(`${src}/`);
    })
    .map((note) => ({ path: note.path, folder: parent }));
}

/** 列表排序：置顶优先，其余按更新时间降序（不改原数组）。 */
export function sortNotesPinned<T extends { pinned?: boolean; updated: number }>(notes: T[]): T[] {
  return [...notes].sort(
    (a, b) => Number(b.pinned ?? false) - Number(a.pinned ?? false) || b.updated - a.updated,
  );
}