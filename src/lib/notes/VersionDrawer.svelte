<script lang="ts">
  /**
   * 版本历史抽屉（B4 契约③）：列表 + 两版对照 + 恢复。
   * 数据走设备面 notes_versions / notes_restore_version（Rust 透传服务端）；
   * 恢复 = 新 rev，成功后由页面触发同步走既有 CAS/冲突流程。
   * 离线/未配对禁用并给一句原因。
   */
  import { call } from '../ipc';
  import type { NoteVersion, NoteVersionList, RemoteSyncStatus } from '../ipc/contract';
  import { toast } from '../../stores/toast.svelte';
  import ConfirmDialog from '../../components/ConfirmDialog.svelte';
  import { diffLines, versionLabel } from './versions';
  import { versionAccess } from './sync';

  let {
    open,
    vault,
    path,
    status,
    onclose,
    onrestored,
  }: {
    open: boolean;
    vault: string;
    path: string | null;
    status: RemoteSyncStatus | null;
    onclose: () => void;
    onrestored: () => void;
  } = $props();

  let versions = $state<NoteVersion[]>([]);
  let loading = $state(false);
  let error = $state('');
  let leftRev = $state<number | null>(null);
  let rightRev = $state<number | null>(null);
  let leftBody = $state('');
  let rightBody = $state('');
  let detailBusy = $state(false);
  let restoring = $state(false);
  let confirmRev = $state<number | null>(null);
  let loadedKey = '';
  let leftToken = 0;
  let rightToken = 0;

  const access = $derived(versionAccess(status));
  const diff = $derived(diffLines(leftBody, rightBody));

  $effect(() => {
    if (!open) {
      loadedKey = '';
      versions = [];
      error = '';
      leftRev = null;
      rightRev = null;
      leftBody = '';
      rightBody = '';
      confirmRev = null;
      return;
    }
    if (!path || !access.enabled) return;
    if (loadedKey === path) return;
    loadedKey = path;
    void loadList();
  });

  async function loadList(): Promise<void> {
    loading = true;
    error = '';
    try {
      const payload = await call<NoteVersionList | NoteVersion[]>('notes_versions', {
        vault,
        path,
      });
      const list = Array.isArray(payload) ? payload : (payload.versions ?? []);
      versions = [...list].sort((a, b) => b.rev - a.rev);
      const newest = versions[0];
      const older = versions[1] ?? newest;
      rightRev = newest?.rev ?? null;
      leftRev = older?.rev ?? null;
      if (leftRev !== null) void loadDetail(leftRev, 'left');
      if (rightRev !== null) void loadDetail(rightRev, 'right');
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
    loading = false;
  }

  async function loadDetail(rev: number, side: 'left' | 'right'): Promise<void> {
    const token = side === 'left' ? ++leftToken : ++rightToken;
    detailBusy = true;
    try {
      const detail = await call<NoteVersion>('notes_versions', { vault, path, rev });
      if (side === 'left' && token === leftToken) leftBody = detail.content ?? '';
      if (side === 'right' && token === rightToken) rightBody = detail.content ?? '';
    } catch (cause) {
      if (side === 'left' && token === leftToken) leftBody = '';
      if (side === 'right' && token === rightToken) rightBody = '';
      error = cause instanceof Error ? cause.message : String(cause);
    }
    detailBusy = false;
  }

  function pickLeft(rev: number): void {
    leftRev = rev;
    void loadDetail(rev, 'left');
  }

  function pickRight(rev: number): void {
    rightRev = rev;
    void loadDetail(rev, 'right');
  }

  async function restore(rev: number): Promise<void> {
    restoring = true;
    error = '';
    try {
      await call('notes_restore_version', { vault, path, rev });
      toast.show(`已恢复 r${rev}，正在同步`, undefined, 4000, 'success');
      onrestored();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
    restoring = false;
  }
</script>

<svelte:window
  onkeydown={(event) => {
    if (open && confirmRev === null && event.key === 'Escape') onclose();
  }}
/>

{#if open}
  <div
    class="fixed inset-0 z-50 flex justify-end bg-black/40"
    role="presentation"
    onclick={onclose}
  >
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <div
      class="flex h-full w-[520px] max-w-full flex-col border-l border-line bg-surface p-[var(--qx-space-4)] shadow-xl"
      role="dialog"
      tabindex="-1"
      aria-modal="true"
      aria-label="版本历史"
      onclick={(event) => event.stopPropagation()}
    >
      <div class="flex items-center gap-[var(--qx-space-2)]">
        <h3 class="text-[length:var(--qx-text-base)] font-medium text-fg">版本历史</h3>
        <span class="min-w-0 flex-1 truncate text-[length:var(--qx-text-xs)] text-muted">{path ?? ''}</span>
        <button
          class="qx-btn qx-btn-ghost rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-sm)]"
          onclick={onclose}
        >
          ✕
        </button>
      </div>

      {#if !access.enabled}
        <p class="mt-[var(--qx-space-3)] text-[length:var(--qx-text-sm)] text-muted">{access.reason}</p>
      {:else if loading}
        <p class="mt-[var(--qx-space-3)] text-[length:var(--qx-text-sm)] text-muted">载入中…</p>
      {:else if versions.length === 0 && !error}
        <p class="mt-[var(--qx-space-3)] text-[length:var(--qx-text-sm)] text-muted">暂无历史版本</p>
      {:else}
        <ul class="mt-[var(--qx-space-3)] max-h-44 shrink-0 overflow-y-auto">
          {#each versions as version (version.rev)}
            <li>
              <div
                class="flex items-center gap-[var(--qx-space-2)] rounded-[var(--qx-radius-md)] px-[var(--qx-space-2)] py-1 {rightRev === version.rev ? 'bg-accent-soft' : 'hover:bg-accent-soft/60'}"
                role="presentation"
                onclick={() => pickRight(version.rev)}
              >
                <button class="min-w-0 flex-1 truncate text-left text-[length:var(--qx-text-xs)] outline-none">
                  <span class="tabular-nums">{versionLabel(version)}</span>
                  <span class="ml-2 text-muted">{version.title}</span>
                </button>
                <button
                  class="qx-btn qx-btn-soft shrink-0 rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]"
                  disabled={restoring}
                  onclick={(event) => {
                    event.stopPropagation();
                    confirmRev = version.rev;
                  }}
                >
                  恢复
                </button>
              </div>
            </li>
          {/each}
        </ul>

        <div class="mt-[var(--qx-space-2)] flex shrink-0 items-center gap-[var(--qx-space-2)] text-[length:var(--qx-text-xs)]">
          <label class="flex min-w-0 flex-1 items-center gap-1">
            <span class="shrink-0 text-muted">旧版</span>
            <select
              class="qx-input min-w-0 flex-1 rounded-md py-0.5 text-xs"
              value={leftRev ?? ''}
              onchange={(event) => pickLeft(Number(event.currentTarget.value))}
            >
              {#each versions as version (version.rev)}
                <option value={version.rev}>{versionLabel(version)}</option>
              {/each}
            </select>
          </label>
          <label class="flex min-w-0 flex-1 items-center gap-1">
            <span class="shrink-0 text-muted">新版</span>
            <select
              class="qx-input min-w-0 flex-1 rounded-md py-0.5 text-xs"
              value={rightRev ?? ''}
              onchange={(event) => pickRight(Number(event.currentTarget.value))}
            >
              {#each versions as version (version.rev)}
                <option value={version.rev}>{versionLabel(version)}</option>
              {/each}
            </select>
          </label>
        </div>

        <div class="mt-[var(--qx-space-2)] min-h-0 flex-1 overflow-y-auto rounded-[var(--qx-radius-md)] border border-line bg-bg p-[var(--qx-space-2)] font-mono text-[length:var(--qx-text-xs)] leading-5">
          {#if detailBusy}
            <p class="text-muted">载入中…</p>
          {:else}
            {#each diff as line, index (index)}
              <div
                class="whitespace-pre-wrap break-all {line.kind === 'add'
                  ? 'bg-accent-soft/60 text-accent'
                  : line.kind === 'del'
                    ? 'bg-danger/10 text-danger'
                    : 'text-muted'}"
              >{line.kind === 'add' ? '+' : line.kind === 'del' ? '−' : ' '} {line.text}</div>
            {/each}
          {/if}
        </div>
      {/if}
      {#if error}
        <p class="mt-[var(--qx-space-2)] shrink-0 text-[length:var(--qx-text-xs)] text-danger">{error}</p>
      {/if}
    </div>
  </div>

  <ConfirmDialog
    open={confirmRev !== null}
    title="恢复版本"
    message="恢复到 r{confirmRev ?? ''}？将生成新版本并同步；当前未保存修改请先保存。"
    confirmLabel="恢复"
    onconfirm={() => {
      const rev = confirmRev;
      confirmRev = null;
      if (rev !== null) void restore(rev);
    }}
    oncancel={() => (confirmRev = null)}
  />
{/if}