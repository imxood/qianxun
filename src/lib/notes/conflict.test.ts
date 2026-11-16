import { describe, expect, it } from 'vitest';
import { conflictBadge, conflictSides, isConflict, parseConflict } from './conflict';

describe('parseConflict', () => {
  it('本地保存冲突副本', () => {
    expect(parseConflict('a-conflict-20261114010101.md')).toEqual({
      originalPath: 'a.md',
      kind: 'local',
      stamp: '20261114010101',
    });
  });

  it('同步远端冲突副本（优先于本地匹配）', () => {
    expect(parseConflict('a.remote-conflict-20261114010101.md')).toEqual({
      originalPath: 'a.md',
      kind: 'remote',
      stamp: '20261114010101',
    });
  });

  it('保留子目录前缀', () => {
    expect(parseConflict('sub/a-conflict-20261114010101.md')?.originalPath).toBe('sub/a.md');
    expect(parseConflict('sub/a.remote-conflict-20261114010101.md')?.originalPath).toBe('sub/a.md');
  });

  it('反斜杠路径归一', () => {
    expect(parseConflict('sub\\a-conflict-20261114010101.md')?.originalPath).toBe('sub/a.md');
  });

  it('非冲突与非法时间戳返回 null', () => {
    expect(parseConflict('plain.md')).toBeNull();
    expect(parseConflict('a-conflict-123.md')).toBeNull();
    expect(parseConflict('a-conflict-.md')).toBeNull();
  });
});

describe('isConflict / conflictBadge / conflictSides', () => {
  it('识别冲突文件', () => {
    expect(isConflict('a-conflict-20261114010101.md')).toBe(true);
    expect(isConflict('plain.md')).toBe(false);
  });

  it('徽标文案', () => {
    expect(conflictBadge('remote')).toBe('同步冲突');
    expect(conflictBadge('local')).toBe('保存冲突');
  });

  it('同步冲突：原文件本地、副本远端', () => {
    expect(conflictSides('remote')).toEqual({
      localSide: 'original',
      remoteSide: 'copy',
      localLabel: '本地保留',
      remoteLabel: '远端版本',
    });
  });

  it('保存冲突：副本本地、原文件磁盘', () => {
    expect(conflictSides('local')).toEqual({
      localSide: 'copy',
      remoteSide: 'original',
      localLabel: '本地编辑',
      remoteLabel: '磁盘当前',
    });
  });
});