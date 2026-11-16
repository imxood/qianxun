/**
 * D5 回归守卫：打开文件/最近文件失效。
 * 根因 opener 无 path scope → openPath 永拒 → recentFiles.record 永不执行。
 * 修复：capabilities 配 scope ** + locate.ts 先经 search_open_guard 应用层护栏
 * （canonicalize+存在性+仅文件+搜索根内）再 openPath，成功才记最近文件。
 * 这里 mock IPC/opener/stores，断言「守卫→打开→记录」链路与失败不记录。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/plugin-opener', () => ({
  openPath: vi.fn(),
  revealItemsInDir: vi.fn(),
}));
vi.mock('../../lib/ipc', () => ({ call: vi.fn() }));
vi.mock('../../stores/recentFiles.svelte', () => ({ recentFiles: { record: vi.fn() } }));
vi.mock('../../stores/search.svelte', () => ({ search: { status: { root: 'E:\\root' } } }));
vi.mock('../../stores/toast.svelte', () => ({ toast: { show: vi.fn() } }));

import { openPath } from '@tauri-apps/plugin-opener';
import { call } from '../../lib/ipc';
import { recentFiles } from '../../stores/recentFiles.svelte';
import { search } from '../../stores/search.svelte';
import { toast } from '../../stores/toast.svelte';
import { openAbsolutePath, openFile } from './locate';

const mockedCall = vi.mocked(call);
const mockedOpen = vi.mocked(openPath);
const mockedRecord = vi.mocked(recentFiles.record);
const mockedToast = vi.mocked(toast.show);

beforeEach(() => {
  vi.clearAllMocks();
  (search as { status: { root: string } | null }).status = { root: 'E:\\root' };
});

describe('openFile（D5）', () => {
  it('守卫放行→打开→记录最近文件', async () => {
    mockedCall.mockResolvedValue('E:\\root\\a.txt');
    mockedOpen.mockResolvedValue(undefined);
    openFile('a.txt');
    await vi.waitFor(() => expect(mockedRecord).toHaveBeenCalledWith('E:\\root\\a.txt'));
    expect(mockedCall).toHaveBeenCalledWith('search_open_guard', { path: 'E:\\root\\a.txt' });
    expect(mockedOpen).toHaveBeenCalledWith('E:\\root\\a.txt');
  });

  it('守卫拒绝时不打开不记录', async () => {
    mockedCall.mockRejectedValue(new Error('文件不在当前搜索根内'));
    openFile('../escape.txt');
    await vi.waitFor(() => expect(mockedToast).toHaveBeenCalled());
    expect(mockedOpen).not.toHaveBeenCalled();
    expect(mockedRecord).not.toHaveBeenCalled();
  });

  it('openPath 失败时不记录', async () => {
    mockedCall.mockResolvedValue('E:\\root\\a.txt');
    mockedOpen.mockRejectedValue(new Error('Not allowed to open path'));
    openFile('a.txt');
    await vi.waitFor(() => expect(mockedToast).toHaveBeenCalled());
    expect(mockedRecord).not.toHaveBeenCalled();
  });

  it('无搜索根时提示且不调 IPC', () => {
    (search as { status: null }).status = null;
    openFile('a.txt');
    expect(mockedToast).toHaveBeenCalledWith('未选择搜索根目录');
    expect(mockedCall).not.toHaveBeenCalled();
  });
});

describe('openAbsolutePath（D5）', () => {
  it('守卫放行→打开→记录规范路径', async () => {
    mockedCall.mockResolvedValue('E:\\root\\b.md');
    mockedOpen.mockResolvedValue(undefined);
    openAbsolutePath('E:\\root\\b.md');
    await vi.waitFor(() => expect(mockedRecord).toHaveBeenCalledWith('E:\\root\\b.md'));
    expect(mockedCall).toHaveBeenCalledWith('search_open_guard', { path: 'E:\\root\\b.md' });
    expect(mockedOpen).toHaveBeenCalledWith('E:\\root\\b.md');
  });
});
