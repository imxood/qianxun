import { describe, expect, it } from 'vitest';
import type { RemoteSyncStatus } from '../ipc/contract';
import { syncStateLabel, versionAccess } from './sync';

const status = (state: RemoteSyncStatus['state']): RemoteSyncStatus => ({
  state,
  lastPullAt: null,
  lastPushAt: null,
  lastError: null,
  cursor: 0,
  lastReport: null,
});

describe('syncStateLabel', () => {
  it('四态文案', () => {
    expect(syncStateLabel('idle')).toBe('已同步');
    expect(syncStateLabel('syncing')).toBe('同步中');
    expect(syncStateLabel('error')).toBe('出错');
    expect(syncStateLabel('off')).toBe('未启用');
    expect(syncStateLabel(undefined)).toBe('未启用');
    expect(syncStateLabel('custom')).toBe('custom');
  });
});

describe('versionAccess', () => {
  it('未配对/出错禁用并给一句原因', () => {
    expect(versionAccess(null)).toEqual({ enabled: false, reason: '未配对远程服务' });
    expect(versionAccess(status('off')).enabled).toBe(false);
    const err = versionAccess(status('error'));
    expect(err.enabled).toBe(false);
    expect(err.reason.length).toBeGreaterThan(0);
  });
  it('idle/syncing 可用', () => {
    expect(versionAccess(status('idle')).enabled).toBe(true);
    expect(versionAccess(status('syncing')).enabled).toBe(true);
  });
});