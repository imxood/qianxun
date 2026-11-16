import { describe, expect, it } from 'vitest';
import { pushRecent, RECENT_LIMIT, type RecentFile } from './recentFiles.svelte';

const base: RecentFile[] = [
  { path: 'C:\\a\\one.ts', name: 'one.ts', at: 1 },
  { path: 'C:\\a\\two.ts', name: 'two.ts', at: 2 },
];

describe('pushRecent', () => {
  it('新路径置顶并取文件名', () => {
    const next = pushRecent(base, 'C:\\b\\three.ts', 9);
    expect(next[0]).toEqual({ path: 'C:\\b\\three.ts', name: 'three.ts', at: 9 });
    expect(next).toHaveLength(3);
  });

  it('已存在路径去重置顶并刷新时间', () => {
    const next = pushRecent(base, 'C:\\a\\one.ts', 9);
    expect(next).toHaveLength(2);
    expect(next[0]).toEqual({ path: 'C:\\a\\one.ts', name: 'one.ts', at: 9 });
    expect(next[1]?.path).toBe('C:\\a\\two.ts');
  });

  it('正斜杠路径也能取文件名', () => {
    const next = pushRecent([], '/home/user/note.md', 1);
    expect(next[0]?.name).toBe('note.md');
  });

  it('超过上限截断最旧', () => {
    let list: RecentFile[] = [];
    for (let i = 0; i < RECENT_LIMIT + 3; i += 1) {
      list = pushRecent(list, `C:\\f\\file${i}.ts`, i);
    }
    expect(list).toHaveLength(RECENT_LIMIT);
    expect(list[0]?.path).toBe(`C:\\f\\file${RECENT_LIMIT + 2}.ts`);
  });

  it('limit 为 0 返回空表', () => {
    expect(pushRecent(base, 'C:\\x.ts', 1, 0)).toEqual([]);
  });
});
