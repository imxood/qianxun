<script lang="ts">
  /**
   * 回收站（B1 0.3 / B4 契约④）：列出 .trash 软删笔记，支持恢复 / 彻底删除 / 清空。
   * 彻底删除走 notes_hard_delete：远端真删（DELETE ?hard=1）+ 本地移除，重拉不带回。
   */
  import { call } from '../ipc';
  import type { NoteMeta } from '../ipc/contract';
  import { toast } from '../../stores/toast.svelte';
  import ConfirmDialog from '../../components/ConfirmDialog.svelte';

  let {
    open,
    vault,
    onclose,
    onrestored,
  }: {
    open: boolean;
    vault: string;
    onclose: () => void;
    onrestored: () => void;
  } = $props();

  let items = $state<NoteMeta[]>([]);
  let loading = $state(false);
  let error = $state('');
  let loaded = $state(false);
  let busy = $state(false);
  let confirmPurge = $state<NoteMeta | null>(null);
  let confirmEmpty = $state(false);

  $effect(() => {
    if (open && !loaded) void load();
    if (!open) {
      loaded = false;
      confirmPurge = null;
      confirmEmpty = false;
    }
  });

  async function load(): Promise<void> {
    loading = true;
    error = '';
    try {
      items = await call<NoteMeta[]>('notes_trash_list', { vault });
      loaded = true;
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
    loading = false;
  }

  async function restore(item: NoteMeta): Promise<void> {
    if (busy) return;
    busy = true;
    try {
      await call<NoteMeta>('notes_restore', { vault, path: item.path });
      toast.show('已恢复', undefined, 4000, 'success');
      await load();
      onrestored();
    } catch (cause) {
      toast.show(cause instanceof Error ? cause.message : '恢复失败', undefined, 5000, 'error');
    }
    busy = false;
  }

  async function purge(item: NoteMeta): Promise<void> {
    busy = true;
    try {
      await call('notes_hard_delete', { vault, path: item.path });
      await load();
    } catch (cause) {
      toast.show(cause instanceof Error ? cause.message : '删除失败', undefined, 5000, 'error');
    }
    busy = false;
  }

  async function emptyAll(): Promise<void> {
    busy = true;
    try {
      for (const item of items) {
        await call('notes_hard_delete', { vault, path: item.path });
      }
      toast.show('回收站已清空', undefined, 4000, 'success');
      await load();
    } catch (cause) {
      toast.show(cause instanceof Error ? cause.message : '清空失败', undefined, 5000, 'error');
      await load();
    }
    busy = false;
  }

  function relative(ms: number): string {
    const diff = Date.now() - ms;
    const minute = 60_000;
    const hour = 60 * minute;
    const day = 24 * hour;
    if (diff < minute) return '刚刚';
    if (diff < hour) return `${Math.floor(diff / minute)} 分钟前`;
    if (diff < day) return `${Math.floor(diff / hour)} 小时前`;
    if (diff < 30 * day) return `${Math.floor(diff / day)} 天前`;
    return new Date(ms).toLocaleDateString();
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-[var(--qx-space-4)]"
    role="presentation"
    onclick={onclose}
  >
    <div
      class="flex max-h-[85vh] w-[560px] max-w-full flex-col rounded-[var(--qx-radius-lg)] border border-line bg-surface p-[var(--qx-space-4)] shadow-xl"
      role="dialog"
      aria-modal="true"
      aria-label="回收站"
      onclick={(event) => event.stopPropagation()}
    >
      <div class="flex items-center gap-[var(--qx-space-2)]">
        <h3 class="text-[length:var(--qx-text-base)] font-medium text-fg">回收站</h3>
        <span class="text-[length:var(--qx-text-xs)] text-muted">{items.length} 篇</span>
        <button
          class="qx-btn qx-btn-danger-outline ml-auto rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]"
          disabled={busy || items.length === 0}
          onclick={() => (confirmEmpty = true)}
        >
          清空
        </button>
        <button class="qx-btn qx-btn-ghost rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-sm)]" onclick={onclose}>✕</button>
      </div>

      <div class="mt-[var(--qx-space-3)] flex-1 overflow-auto">
        {#if loading}
          <p class="text-[length:var(--qx-text-sm)] text-muted">载入中…</p>
        {:else if error}
          <p class="text-[length:var(--qx-text-sm)] text-danger">{error}</p>
        {:else if items.length === 0}
          <p class="py-[var(--qx-space-6)] text-center text-[length:var(--qx-text-sm)] text-muted">回收站为空</p>
        {:else}
          <ul class="flex flex-col gap-[var(--qx-space-1)]">
            {#each items as item (item.path)}
              <li class="flex items-center gap-[var(--qx-space-2)] rounded-[var(--qx-radius-md)] border border-line bg-card px-[var(--qx-space-3)] py-[var(--qx-space-2)]">
                <div class="min-w-0 flex-1">
                  <p class="truncate text-[length:var(--qx-text-sm)] text-fg">{item.title}</p>
                  <p class="truncate text-[length:var(--qx-text-xs)] text-muted">{item.excerpt || '（无正文）'} · {relative(item.updated)}</p>
                </div>
                <button class="qx-btn qx-btn-soft rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]" disabled={busy} onclick={() => restore(item)}>恢复</button>
                <button class="qx-btn qx-btn-danger-outline rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]" disabled={busy} onclick={() => (confirmPurge = item)}>删除</button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  </div>

  <ConfirmDialog
    open={confirmPurge !== null}
    title="彻底删除"
    message="彻底删除「{confirmPurge?.title ?? ''}」？本地与远端均不可恢复。"
    confirmLabel="彻底删除"
    danger
    onconfirm={() => {
      const item = confirmPurge;
      confirmPurge = null;
      if (item) void purge(item);
    }}
    oncancel={() => (confirmPurge = null)}
  />

  <ConfirmDialog
    open={confirmEmpty}
    title="清空回收站"
    message="彻底删除全部 {items.length} 篇？本地与远端均不可恢复。"
    confirmLabel="清空"
    danger
    onconfirm={() => {
      confirmEmpty = false;
      void emptyAll();
    }}
    oncancel={() => (confirmEmpty = false)}
  />
{/if}