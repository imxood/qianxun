/** 命令面板纯逻辑（B3 任务 3）：过滤与键盘索引。组件只负责渲染与执行。 */

export type PaletteGroup = 'page' | 'action' | 'recent';

export interface PaletteEntry {
  id: string;
  group: PaletteGroup;
  label: string;
  /** 副标题（路径/快捷键提示），参与过滤。 */
  hint?: string;
  /** 额外搜索词（拼音/英文别名），参与过滤但不渲染。 */
  keywords?: string;
}

export const GROUP_LABELS: Record<PaletteGroup, string> = {
  page: '功能页',
  action: '动作',
  recent: '最近文件',
};

/** 大小写不敏感的子串过滤；空查询原样返回（保持调用方给的分组顺序）。 */
export function filterEntries(entries: PaletteEntry[], query: string): PaletteEntry[] {
  const q = query.trim().toLowerCase();
  if (!q) return entries;
  return entries.filter((entry) =>
    `${entry.label} ${entry.hint ?? ''} ${entry.keywords ?? ''} ${entry.id}`
      .toLowerCase()
      .includes(q),
  );
}

/** 环形移动选中项（↑↓ 越界回绕）；空列表恒 0。 */
export function nextIndex(current: number, delta: number, len: number): number {
  if (len <= 0) return 0;
  return (((current + delta) % len) + len) % len;
}

/** 结果集变化后把选中项夹回合法区间。 */
export function clampIndex(index: number, len: number): number {
  if (len <= 0) return 0;
  return Math.min(Math.max(index, 0), len - 1);
}
