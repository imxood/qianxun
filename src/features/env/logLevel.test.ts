import { describe, expect, it } from 'vitest';
import { filterLogs, lineLevel } from './logLevel';

describe('lineLevel', () => {
  it('显式 [level] 优先', () => {
    expect(lineLevel('2026-11-17 03:00:00 [info] 启动')).toBe('info');
    expect(lineLevel('2026-11-17 03:00:00 [warn] 重试')).toBe('warn');
    expect(lineLevel('2026-11-17 03:00:00 [warning] 重试')).toBe('warn');
    expect(lineLevel('2026-11-17 03:00:00 [error] 失败')).toBe('error');
    expect(lineLevel('2026-11-17 03:00:00 [panic] 崩溃')).toBe('error');
    expect(lineLevel('2026-11-17 03:00:00 [debug] 细节')).toBe('info');
  });

  it('显式级别大小写不敏感', () => {
    expect(lineLevel('[ERROR] x')).toBe('error');
    expect(lineLevel('[Warn] x')).toBe('warn');
  });

  it('⚠ 前缀（harness stderr）判 error', () => {
    expect(lineLevel('⚠ something failed')).toBe('error');
  });

  it('[tool.stderr] 判 error', () => {
    expect(lineLevel('[laya.stderr] boom')).toBe('error');
    expect(lineLevel('[qwen.stdout] ok')).toBe('info');
  });

  it('无信号默认 info', () => {
    expect(lineLevel('普通一行日志')).toBe('info');
    expect(lineLevel('')).toBe('info');
  });
});

describe('filterLogs', () => {
  const lines = ['[info] a', '[warn] b', '⚠ c', 'plain d'];

  it('all 原样返回', () => {
    expect(filterLogs(lines, 'all')).toEqual(lines);
  });

  it('按级别过滤', () => {
    expect(filterLogs(lines, 'info')).toEqual(['[info] a', 'plain d']);
    expect(filterLogs(lines, 'warn')).toEqual(['[warn] b']);
    expect(filterLogs(lines, 'error')).toEqual(['⚠ c']);
  });

  it('空表返回空表', () => {
    expect(filterLogs([], 'error')).toEqual([]);
  });
});
