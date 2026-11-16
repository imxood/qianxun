/**
 * 日志级别解析与过滤（B3 任务 7，纯函数供 vitest）。
 *
 * 行来源（EnvPage displayLogs）：
 * - harness.logs：DSH stdout/stderr，stderr 行带「⚠ 」前缀（harness store :93）。
 * - procLogs：侧车/进程日志，形如 `[laya.stdout] …` / `[qwen.stderr] …`。
 * - shell 日志（logging.rs）形如 `{ts} [{level}] {msg}`，诊断页用；这里一并识别。
 */
export type LogLevel = 'info' | 'warn' | 'error';
export type LevelFilter = 'all' | LogLevel;

/** 解析单行级别。显式 [level] 优先；其次 stderr 信号；其余 info。 */
export function lineLevel(line: string): LogLevel {
  const explicit = line.match(/\[(debug|trace|info|warn|warning|error|panic)\]/i);
  if (explicit) {
    const level = explicit[1]?.toLowerCase() ?? '';
    if (level === 'error' || level === 'panic') return 'error';
    if (level === 'warn' || level === 'warning') return 'warn';
    return 'info';
  }
  if (line.startsWith('⚠')) return 'error';
  if (/\[[\w.-]+\.stderr\]/.test(line)) return 'error';
  return 'info';
}

/** 按级别过滤；'all' 原样返回。 */
export function filterLogs(lines: string[], filter: LevelFilter): string[] {
  if (filter === 'all') return lines;
  return lines.filter((line) => lineLevel(line) === filter);
}
