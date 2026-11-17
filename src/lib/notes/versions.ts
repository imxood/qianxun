/**
 * B4 契约③：版本对照纯函数（两版正文行级 diff + 展示标签）。
 * createdAt 为服务端 Unix 秒口径（×1000 显示）。
 */
import type { NoteVersion } from '../ipc/contract';

export interface DiffLine {
  kind: 'same' | 'add' | 'del';
  text: string;
}

/**
 * 行级对照（LCS）：del=旧版独有，add=新版独有。
 * 超过 maxLines 行退化为整块对照（避免 O(n²) 爆内存）。
 */
export function diffLines(oldText: string, newText: string, maxLines = 400): DiffLine[] {
  const left = oldText.split('\n');
  const right = newText.split('\n');
  if (left.length > maxLines || right.length > maxLines) {
    return [
      ...left.map((text): DiffLine => ({ kind: 'del', text })),
      ...right.map((text): DiffLine => ({ kind: 'add', text })),
    ];
  }
  const n = left.length;
  const m = right.length;
  const dp: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  const cell = (i: number, j: number): number => dp[i]?.[j] ?? 0;
  for (let i = n - 1; i >= 0; i -= 1) {
    const row = dp[i];
    if (!row) continue;
    for (let j = m - 1; j >= 0; j -= 1) {
      row[j] =
        left[i] === right[j] ? cell(i + 1, j + 1) + 1 : Math.max(cell(i + 1, j), cell(i, j + 1));
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    const l = left[i] ?? '';
    const r = right[j] ?? '';
    if (l === r) {
      out.push({ kind: 'same', text: l });
      i += 1;
      j += 1;
    } else if (cell(i + 1, j) >= cell(i, j + 1)) {
      out.push({ kind: 'del', text: l });
      i += 1;
    } else {
      out.push({ kind: 'add', text: r });
      j += 1;
    }
  }
  while (i < n) {
    out.push({ kind: 'del', text: left[i] ?? '' });
    i += 1;
  }
  while (j < m) {
    out.push({ kind: 'add', text: right[j] ?? '' });
    j += 1;
  }
  return out;
}

/** 秒级时间戳 → 本地「YYYY-MM-DD HH:mm」。 */
export function formatVersionTime(seconds: number): string {
  const d = new Date(seconds * 1000);
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function versionLabel(version: Pick<NoteVersion, 'rev' | 'createdAt'>): string {
  return `r${version.rev} · ${formatVersionTime(version.createdAt)}`;
}