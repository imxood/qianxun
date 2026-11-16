/**
 * 冲突副本识别（纯函数）：从文件名解析两类冲突副本及其原笔记路径。
 *
 * - 本地保存冲突：`<stem>-conflict-<14位时间戳>.md`（notes_save 乐观并发落副本，
 *   副本 = 用户提交的编辑，原文件 = 磁盘/它程序当前版本）。
 * - 同步远端冲突：`<stem>.remote-conflict-<14位时间戳>.md`（sync pull 本地 dirty
 *   时落副本，副本 = 远端内容，原文件 = 本地保留版本）。
 *
 * 两类副本都是库内正常 .md（出现在 notes_list，同步侧跳过），前端据文件名识别。
 */

export type ConflictKind = 'local' | 'remote';

export interface ConflictInfo {
  /** 被冲突的原笔记相对路径。 */
  originalPath: string;
  kind: ConflictKind;
  /** 时间戳串 yyyymmddHHMMSS。 */
  stamp: string;
}

const REMOTE_RE = /^(.*)\.remote-conflict-(\d{14})\.md$/;
const LOCAL_RE = /^(.*)-conflict-(\d{14})\.md$/;

function dirOf(path: string): string {
  const norm = path.replace(/\\/g, '/');
  const idx = norm.lastIndexOf('/');
  return idx === -1 ? '' : norm.slice(0, idx + 1);
}

/** 解析冲突副本；非冲突文件返回 null。remote 先匹配（其名也含 `-conflict-`）。 */
export function parseConflict(path: string): ConflictInfo | null {
  const norm = path.replace(/\\/g, '/');
  const name = norm.split('/').pop() ?? norm;
  const remote = name.match(REMOTE_RE);
  if (remote) {
    return { originalPath: `${dirOf(norm)}${remote[1] ?? ''}.md`, kind: 'remote', stamp: remote[2] ?? '' };
  }
  const local = name.match(LOCAL_RE);
  if (local) {
    return { originalPath: `${dirOf(norm)}${local[1] ?? ''}.md`, kind: 'local', stamp: local[2] ?? '' };
  }
  return null;
}

export function isConflict(path: string): boolean {
  return parseConflict(path) !== null;
}

/** 列表徽标文案。 */
export function conflictBadge(kind: ConflictKind): string {
  return kind === 'remote' ? '同步冲突' : '保存冲突';
}

/**
 * 左右对照的两侧映射：哪一侧是「本地」、哪一侧是「远端/其他」。
 * - remote（同步）：原文件 = 本地保留，副本 = 远端版本。
 * - local（保存）：副本 = 本地编辑，原文件 = 磁盘当前。
 */
export function conflictSides(kind: ConflictKind) {
  if (kind === 'remote') {
    return {
      localSide: 'original' as const,
      remoteSide: 'copy' as const,
      localLabel: '本地保留',
      remoteLabel: '远端版本',
    };
  }
  return {
    localSide: 'copy' as const,
    remoteSide: 'original' as const,
    localLabel: '本地编辑',
    remoteLabel: '磁盘当前',
  };
}