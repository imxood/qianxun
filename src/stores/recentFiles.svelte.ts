/**
 * 最近打开的文件（B3 任务 3：命令面板「最近文件」组的数据源）。
 * 存绝对路径：搜索根可能换，相对路径会失效。localStorage 持久化，上限 10。
 */

export interface RecentFile {
  /** 绝对路径。 */
  path: string;
  /** 文件名（渲染用）。 */
  name: string;
  /** 最近打开时间（epoch ms）。 */
  at: number;
}

export const RECENT_LIMIT = 10;
const STORAGE_KEY = 'qx.recentFiles';

/** 纯函数：去重置顶 + 截断。path 已存在则移到首位并刷新时间。 */
export function pushRecent(
  list: RecentFile[],
  path: string,
  now: number,
  limit: number = RECENT_LIMIT,
): RecentFile[] {
  const name = path.split(/[\\/]/).pop() || path;
  const rest = list.filter((file) => file.path !== path);
  return [{ path, name, at: now }, ...rest].slice(0, Math.max(0, limit));
}

function readStored(): RecentFile[] {
  try {
    if (typeof localStorage === 'undefined') return [];
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (item): item is RecentFile =>
          typeof item === 'object' &&
          item !== null &&
          typeof (item as RecentFile).path === 'string' &&
          typeof (item as RecentFile).name === 'string' &&
          typeof (item as RecentFile).at === 'number',
      )
      .slice(0, RECENT_LIMIT);
  } catch {
    return [];
  }
}

function persist(items: RecentFile[]): void {
  try {
    if (typeof localStorage === 'undefined') return;
    localStorage.setItem(STORAGE_KEY, JSON.stringify(items));
  } catch {
    // 存储满/隐私模式：最近文件只是便利功能，静默降级。
  }
}

class RecentFilesStore {
  items: RecentFile[] = $state(readStored());

  record(path: string): void {
    this.items = pushRecent(this.items, path, Date.now());
    persist(this.items);
  }
}

export const recentFiles = new RecentFilesStore();
