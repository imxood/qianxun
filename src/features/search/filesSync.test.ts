import { describe, expect, it } from 'vitest';
import type { FileHit } from '../../lib/ipc/contract';
import { syncFirstPage } from './filesSync';

const hit = (path: string): FileHit => ({ path, score: 1000, offsets: [], size: 1, mtime: 0 });

/**
 * D4 回归守卫：搜索预览死循环（effect_update_depth_exceeded）。
 * 根因是 $effect 读写同一 accumulated state 且重同步分支恒真。
 * 修复把判定收敛为纯函数 syncFirstPage：result 引用不变 → no-op（null），
 * effect 只依赖 filesResult，不再自触发。有结果时返回新累积 → 预览可加载。
 */
describe('syncFirstPage（D4）', () => {
  it('result 引用不变返回 null（no-op，杜绝自触发死循环）', () => {
    const result = { items: [hit('a.ts')] };
    expect(syncFirstPage(result, result)).toBeNull();
  });

  it('有搜索结果时返回新累积（预览得以加载）', () => {
    const result = { items: [hit('a.ts'), hit('b.md')] };
    const sync = syncFirstPage(result, null);
    expect(sync).not.toBeNull();
    expect(sync?.items.map((h) => h.path)).toEqual(['a.ts', 'b.md']);
    expect(sync?.pages).toBe(1);
  });

  it('新 result 引用（重新搜索）覆写累积', () => {
    const old = { items: [hit('a.ts')] };
    const next = { items: [hit('c.ts')] };
    const sync = syncFirstPage(next, old);
    expect(sync?.items.map((h) => h.path)).toEqual(['c.ts']);
  });

  it('result 为 null 清空累积', () => {
    const sync = syncFirstPage(null, { items: [hit('a.ts')] });
    expect(sync).toEqual({ items: [], pages: 0 });
  });

  it('空 items 页 pages=0', () => {
    const sync = syncFirstPage({ items: [] }, null);
    expect(sync).toEqual({ items: [], pages: 0 });
  });

  it('返回拷贝而非原数组（续页追加不污染 store 快照）', () => {
    const result = { items: [hit('a.ts')] };
    const sync = syncFirstPage(result, null);
    expect(sync?.items).not.toBe(result.items);
    expect(sync?.items).toEqual(result.items);
  });
});
