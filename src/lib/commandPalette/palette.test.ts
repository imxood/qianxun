import { describe, expect, it } from 'vitest';
import { clampIndex, filterEntries, nextIndex, type PaletteEntry } from './palette';

const entries: PaletteEntry[] = [
  { id: 'page:remote', group: 'page', label: '远程', keywords: 'remote' },
  { id: 'page:notes', group: 'page', label: '笔记', keywords: 'notes' },
  { id: 'action:new-note', group: 'action', label: '新建笔记', keywords: 'note new' },
  { id: 'recent:C:\\a\\Foo.ts', group: 'recent', label: 'Foo.ts', hint: 'C:\\a\\Foo.ts' },
];

describe('filterEntries', () => {
  it('空查询原样返回', () => {
    expect(filterEntries(entries, '')).toEqual(entries);
    expect(filterEntries(entries, '   ')).toEqual(entries);
  });

  it('按标签子串过滤', () => {
    expect(filterEntries(entries, '笔记').map((e) => e.id)).toEqual([
      'page:notes',
      'action:new-note',
    ]);
  });

  it('大小写不敏感且匹配 keywords 与 hint', () => {
    expect(filterEntries(entries, 'REMOTE').map((e) => e.id)).toEqual(['page:remote']);
    expect(filterEntries(entries, 'foo.ts').map((e) => e.id)).toEqual(['recent:C:\\a\\Foo.ts']);
  });

  it('无匹配返回空表', () => {
    expect(filterEntries(entries, '不存在')).toEqual([]);
  });
});

describe('nextIndex', () => {
  it('越界回绕', () => {
    expect(nextIndex(2, 1, 3)).toBe(0);
    expect(nextIndex(0, -1, 3)).toBe(2);
  });

  it('正常移动', () => {
    expect(nextIndex(0, 1, 3)).toBe(1);
    expect(nextIndex(2, -1, 3)).toBe(1);
  });

  it('空列表恒 0', () => {
    expect(nextIndex(0, 1, 0)).toBe(0);
    expect(nextIndex(5, -1, -1)).toBe(0);
  });
});

describe('clampIndex', () => {
  it('夹回合法区间', () => {
    expect(clampIndex(9, 3)).toBe(2);
    expect(clampIndex(-2, 3)).toBe(0);
    expect(clampIndex(1, 3)).toBe(1);
  });

  it('空列表恒 0', () => {
    expect(clampIndex(5, 0)).toBe(0);
  });
});
