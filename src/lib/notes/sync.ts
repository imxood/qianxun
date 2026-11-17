/**
 * B4 契约⑦：同步状态文案与功能门禁（notes 与 remote 页共用口径）。
 */
import type { RemoteSyncStatus } from '../ipc/contract';

export type SyncState = RemoteSyncStatus['state'];

export function syncStateLabel(state: SyncState | undefined): string {
  switch (state) {
    case 'idle':
      return '已同步';
    case 'syncing':
      return '同步中';
    case 'error':
      return '出错';
    case 'off':
      return '未启用';
    default:
      // 未知状态原样展示（与 RemotePage 旧口径一致）。
      return state ?? '未启用';
  }
}

/** 版本历史门禁：离线/未配对禁用并给一句原因。 */
export function versionAccess(status: RemoteSyncStatus | null): {
  enabled: boolean;
  reason: string;
} {
  if (!status || status.state === 'off') return { enabled: false, reason: '未配对远程服务' };
  if (status.state === 'error') return { enabled: false, reason: '远程不可达，先恢复连接' };
  return { enabled: true, reason: '' };
}