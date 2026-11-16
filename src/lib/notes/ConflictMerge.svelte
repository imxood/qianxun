<script lang="ts">
  /**
   * 冲突合并（B1 0.3）：左右对照本地 vs 远端，选择保留一侧或手动合并。
   * 复用现有冲突副本数据（notes_save / sync pull 落的 .md 副本），解决后副本移入回收站。
   */
  import { call } from '../ipc';
  import type { NoteContent, NoteMeta, NoteSaveResult } from '../ipc/contract';
  import { toast } from '../../stores/toast.svelte';
  import ConfirmDialog from '../../components/ConfirmDialog.svelte';
  import { conflictBadge, conflictSides, parseConflict } from './conflict';

  let {
    open,
    vault,
    conflict,
    onclose,
    onresolved,
  }: {
    open: boolean;
    vault: string;
    conflict: NoteMeta | null;
    onclose: () => void;
    onresolved: () => void;
  } = $props();

  let info = $derived(conflict ? parseConflict(conflict.path) : null);
  let sides = $derived(info ? conflictSides(info.kind) : null);

  let copyContent = $state<NoteContent | null>(null);
  let originalContent = $state<NoteContent | null>(null);
  let loading = $state(false);
  let loadError = $state('');
  let loadedFor = $state('');
  let merging = $state(false);
  let mergeText = $state('');
  let busy = $state(false);
  let confirmChoice = $state<'local' | 'remote' | null>(null);

  let localContent = $derived(
    sides?.localSide === 'copy' ? copyContent : originalContent,
  );
  let remoteContent = $derived(
    sides?.remoteSide === 'copy' ? copyContent : originalContent,
  );

  $effect(() => {
    if (open && conflict && info && conflict.path !== loadedFor) {
      void load(conflict.path, info.originalPath);
    }
    if (!open) {
      loadedFor = '';
      merging = false;
      confirmChoice = null;
    }
  });

  async function load(copyPath: string, originalPath: string): Promise<void> {
    loading = true;
    loadError = '';
    try {
      const [copy, original] = await Promise.all([
        call<NoteContent>('notes_read', { vault, path: copyPath }),
        call<NoteContent>('notes_read', { vault, path: originalPath }),
      ]);
      copyContent = copy;
      originalContent = original;
      mergeText = (sides?.localSide === 'copy' ? copy : original).body;
      loadedFor = copyPath;
    } catch (cause) {
      loadError = cause instanceof Error ? cause.message : String(cause);
    }
    loading = false;
  }

  async function writeOriginal(
    title: string,
    tags: string[],
    body: string,
  ): Promise<boolean> {
    if (!info || !originalContent) return false;
    const result = await call<NoteSaveResult>('notes_save', {
      vault,
      path: info.originalPath,
      title,
      tags,
      body,
      expectedUpdated: originalContent.meta.updated,
    });
    if (result.outcome === 'conflict') {
      toast.show('原文件已被改动，请重新打开冲突', undefined, 5000, 'warning');
      loadedFor = '';
      return false;
    }
    return true;
  }

  async function resolve(body: string, title: string, tags: string[]): Promise<void> {
    if (!conflict || busy) return;
    busy = true;
    try {
      const ok = await writeOriginal(title, tags, body);
      if (ok) {
        await call('notes_delete', { vault, path: conflict.path });
        toast.show('冲突已解决', undefined, 4000, 'success');
        onresolved();
        onclose();
      }
    } catch (cause) {
      toast.show(cause instanceof Error ? cause.message : '解决冲突失败', undefined, 5000, 'error');
    }
    busy = false;
  }

  function choose(side: 'local' | 'remote'): void {
    confirmChoice = side;
  }

  function confirmResolve(): void {
    const side = confirmChoice;
    confirmChoice = null;
    const chosen = side === 'local' ? localContent : remoteContent;
    if (!chosen) return;
    void resolve(chosen.body, chosen.meta.title, chosen.meta.tags);
  }

  function saveMerge(): void {
    if (!localContent) return;
    void resolve(mergeText, localContent.meta.title, localContent.meta.tags);
  }

  const pane =
    'max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-[var(--qx-radius-md)] border border-line bg-card p-[var(--qx-space-3)] text-[length:var(--qx-text-sm)] leading-6 text-fg';
</script>

{#if open && conflict && info && sides}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/40 p-[var(--qx-space-4)]"
    role="presentation"
    onclick={onclose}
  >
    <div
      class="flex max-h-[85vh] w-[760px] max-w-full flex-col rounded-[var(--qx-radius-lg)] border border-line bg-surface p-[var(--qx-space-4)] shadow-xl"
      role="dialog"
      aria-modal="true"
      aria-label="冲突解决"
      onclick={(event) => event.stopPropagation()}
    >
      <div class="flex items-center gap-[var(--qx-space-2)]">
        <h3 class="text-[length:var(--qx-text-base)] font-medium text-fg">冲突解决</h3>
        <span class="rounded-[var(--qx-radius-full)] bg-accent-soft px-2 py-0.5 text-[length:var(--qx-text-xs)] text-accent">
          {conflictBadge(info.kind)}
        </span>
        <span class="truncate text-[length:var(--qx-text-xs)] text-muted">{info.originalPath}</span>
        <button class="qx-btn qx-btn-ghost ml-auto rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-sm)]" onclick={onclose}>✕</button>
      </div>

      {#if loading}
        <p class="mt-[var(--qx-space-4)] text-[length:var(--qx-text-sm)] text-muted">载入中…</p>
      {:else if loadError}
        <p class="mt-[var(--qx-space-4)] text-[length:var(--qx-text-sm)] text-danger">{loadError}</p>
      {:else if merging}
        <label class="mt-[var(--qx-space-3)] flex flex-1 flex-col gap-1">
          <span class="text-[length:var(--qx-text-xs)] text-muted">合并结果（写入原笔记）</span>
          <textarea
            class="qx-input min-h-64 flex-1 resize-none font-mono text-[length:var(--qx-text-sm)] leading-6"
            bind:value={mergeText}
          ></textarea>
        </label>
        <div class="mt-[var(--qx-space-3)] flex justify-end gap-[var(--qx-space-2)]">
          <button class="qx-btn qx-btn-ghost rounded-[var(--qx-radius-md)] px-3 py-1.5 text-[length:var(--qx-text-sm)]" onclick={() => (merging = false)}>取消</button>
          <button class="qx-btn qx-btn-primary rounded-[var(--qx-radius-md)] px-3 py-1.5 text-[length:var(--qx-text-sm)]" disabled={busy} onclick={saveMerge}>保存合并</button>
        </div>
      {:else}
        <div class="mt-[var(--qx-space-3)] grid flex-1 grid-cols-2 gap-[var(--qx-space-3)] overflow-hidden">
          <div class="flex flex-col gap-1">
            <span class="text-[length:var(--qx-text-xs)] font-medium text-fg">{sides.localLabel}</span>
            <div class={pane}>{localContent?.body ?? ''}</div>
          </div>
          <div class="flex flex-col gap-1">
            <span class="text-[length:var(--qx-text-xs)] font-medium text-fg">{sides.remoteLabel}</span>
            <div class={pane}>{remoteContent?.body ?? ''}</div>
          </div>
        </div>
        <div class="mt-[var(--qx-space-3)] flex flex-wrap justify-end gap-[var(--qx-space-2)]">
          <button class="qx-btn qx-btn-outline rounded-[var(--qx-radius-md)] px-3 py-1.5 text-[length:var(--qx-text-sm)]" disabled={busy} onclick={() => (merging = true)}>手动合并</button>
          <button class="qx-btn qx-btn-ghost rounded-[var(--qx-radius-md)] px-3 py-1.5 text-[length:var(--qx-text-sm)]" disabled={busy} onclick={onclose}>都保留</button>
          <button class="qx-btn qx-btn-soft rounded-[var(--qx-radius-md)] px-3 py-1.5 text-[length:var(--qx-text-sm)]" disabled={busy} onclick={() => choose('remote')}>用{sides.remoteLabel}</button>
          <button class="qx-btn qx-btn-primary rounded-[var(--qx-radius-md)] px-3 py-1.5 text-[length:var(--qx-text-sm)]" disabled={busy} onclick={() => choose('local')}>用{sides.localLabel}</button>
        </div>
      {/if}
    </div>
  </div>

  <ConfirmDialog
    open={confirmChoice !== null}
    title="解决冲突"
    message="将用所选一侧覆盖原笔记，冲突副本移入回收站（可找回）。"
    confirmLabel="覆盖并解决"
    danger
    onconfirm={confirmResolve}
    oncancel={() => (confirmChoice = null)}
  />
{/if}