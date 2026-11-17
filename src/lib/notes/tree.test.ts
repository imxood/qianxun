import { describe, expect, it } from 'vitest';
import {
  buildFolderTree,
  deleteFolderMap,
  filterByFolder,
  normalizeFolder,
  renameFolderMap,
  sortNotesPinned,
} from './tree';

const note = (path: string, folder: string, pinned = false, updated = 0) => ({
  path,
  folder,
  pinned,
  updated,
  title: path,
  tags: [],
  excerpt: '',
  size: 0,
});

describe('normalizeFolder', () => {
  it('与 Rust 同口径：去空白/空段/./..，反斜杠归一', () => {
    expect(normalizeFolder('/a//b/../c\\')).toBe('a/b/c');
    expect(normalizeFolder('  生活 / 旅行 ')).toBe('生活/旅行');
    expect(normalizeFolder('')).toBe('');
    expect(normalizeFolder('..')).toBe('');
  });
});

describe('buildFolderTree', () => {
  it('聚合层级与计数（直属/子树）', () => {
    const tree = buildFolderTree([
      note('a.md', ''),
      note('b.md', '生活'),
      note('c.md', '生活/旅行'),
      note('d.md', '生活/旅行'),
      note('e.md', '工作'),
    ]);
    expect(tree.total).toBe(5);
    expect(tree.count).toBe(1);
    expect(tree.children.map((c) => c.name)).toEqual(['工作', '生活']);
    const life = tree.children.find((c) => c.name === '生活')!;
    expect(life.count).toBe(1);
    expect(life.total).toBe(3);
    expect(life.children[0]!.path).toBe('生活/旅行');
    expect(life.children[0]!.total).toBe(2);
  });

  it('空文件夹（会话级）出现但计数 0；缺失父层自动补齐', () => {
    const tree = buildFolderTree([note('a.md', 'a/b/c')], ['空文件夹']);
    // zh 排序口径：汉字先于拉丁字母。
    expect(tree.children.map((c) => c.name)).toEqual(['空文件夹', 'a']);
    const a = tree.children[1]!;
    expect(a.count).toBe(0);
    expect(a.total).toBe(1);
    expect(a.children[0]!.children[0]!.path).toBe('a/b/c');
    expect(tree.children[0]!.total).toBe(0);
  });

  it('folder 脏值归一后聚合', () => {
    const tree = buildFolderTree([note('a.md', '/生活//旅行/'), note('b.md', '生活/旅行')]);
    expect(tree.children).toHaveLength(1);
    expect(tree.children[0]!.children[0]!.total).toBe(2);
  });
});

describe('filterByFolder', () => {
  const notes = [note('a.md', ''), note('b.md', '生活'), note('c.md', '生活/旅行'), note('d.md', '生活家')];
  it('根 = 全部', () => {
    expect(filterByFolder(notes, '')).toHaveLength(4);
  });
  it('前缀含子文件夹，不误配同前缀兄弟', () => {
    expect(filterByFolder(notes, '生活').map((n) => n.path)).toEqual(['b.md', 'c.md']);
    expect(filterByFolder(notes, '生活/旅行').map((n) => n.path)).toEqual(['c.md']);
  });
});

describe('renameFolderMap', () => {
  const notes = [
    note('a.md', '生活'),
    note('b.md', '生活/旅行'),
    note('c.md', '生活家'),
    note('d.md', ''),
  ];
  it('子树整体改写，兄弟与根不受影响', () => {
    expect(renameFolderMap(notes, '生活', '日常')).toEqual([
      { path: 'a.md', folder: '日常' },
      { path: 'b.md', folder: '日常/旅行' },
    ]);
  });
  it('同名/空源不动', () => {
    expect(renameFolderMap(notes, '生活', '生活')).toEqual([]);
    expect(renameFolderMap(notes, '', 'x')).toEqual([]);
  });
});

describe('deleteFolderMap', () => {
  it('子树展平到父层', () => {
    const notes = [note('a.md', '生活'), note('b.md', '生活/旅行'), note('c.md', '工作')];
    expect(deleteFolderMap(notes, '生活')).toEqual([
      { path: 'a.md', folder: '' },
      { path: 'b.md', folder: '' },
    ]);
    expect(deleteFolderMap(notes, '生活/旅行')).toEqual([{ path: 'b.md', folder: '生活' }]);
  });
});

describe('sortNotesPinned', () => {
  it('置顶优先，其余更新时间降序；不改原数组', () => {
    const notes = [
      note('old.md', '', false, 1),
      note('pin-old.md', '', true, 2),
      note('new.md', '', false, 9),
      note('pin-new.md', '', true, 3),
    ];
    expect(sortNotesPinned(notes).map((n) => n.path)).toEqual([
      'pin-new.md',
      'pin-old.md',
      'new.md',
      'old.md',
    ]);
    expect(notes[0]!.path).toBe('old.md');
  });
});