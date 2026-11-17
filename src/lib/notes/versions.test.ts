import { describe, expect, it } from 'vitest';
import { diffLines, formatVersionTime, versionLabel } from './versions';

describe('diffLines', () => {
  it('相同文本全 same', () => {
    expect(diffLines('a\nb', 'a\nb')).toEqual([
      { kind: 'same', text: 'a' },
      { kind: 'same', text: 'b' },
    ]);
  });

  it('行级增删对照', () => {
    expect(diffLines('a\nb\nc', 'a\nx\nc')).toEqual([
      { kind: 'same', text: 'a' },
      { kind: 'del', text: 'b' },
      { kind: 'add', text: 'x' },
      { kind: 'same', text: 'c' },
    ]);
  });

  it('纯增/纯删', () => {
    expect(diffLines('', 'a')).toEqual([
      { kind: 'del', text: '' },
      { kind: 'add', text: 'a' },
    ]);
    expect(diffLines('a\nb', 'a')).toEqual([
      { kind: 'same', text: 'a' },
      { kind: 'del', text: 'b' },
    ]);
  });

  it('超行数上限退化整块对照（不爆内存）', () => {
    const big = Array.from({ length: 500 }, (_, i) => `l${i}`).join('\n');
    const lines = diffLines(big, `${big}\nextra`, 400);
    expect(lines).toHaveLength(1001);
    expect(lines[0]!.kind).toBe('del');
    expect(lines[500]!.kind).toBe('add');
  });
});

describe('版本标签', () => {
  it('createdAt 秒级 ×1000 显示', () => {
    // 2026-11-17 00:00 UTC = 1763337600；本地时区相关，只验证结构与时区换算。
    const label = versionLabel({ rev: 7, createdAt: 1763337600 });
    expect(label.startsWith('r7 · ')).toBe(true);
    expect(/\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/.test(label)).toBe(true);
    const d = new Date(1763337600 * 1000);
    expect(formatVersionTime(1763337600)).toContain(String(d.getFullYear()));
  });
});