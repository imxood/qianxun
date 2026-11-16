<script lang="ts">
  /**
   * 全局命令面板（B3 任务 3）：Ctrl+K 唤起。
   * 功能页跳转 + 动作（新建笔记/生成配对码/打开诊断）+ 最近文件。
   * 焦点陷阱：面板内唯一可聚焦元素是输入框，Tab 不外逃；关闭还原焦点。
   */
  import { tick } from 'svelte';
  import {
    clampIndex,
    filterEntries,
    GROUP_LABELS,
    nextIndex,
    type PaletteEntry,
  } from '../lib/commandPalette/palette';
  import { paletteIntents } from '../lib/commandPalette/intents.svelte';
  import { openAbsolutePath } from '../features/search/locate';
  import { NAV_PAGES, nav, type PageId } from '../stores/nav.svelte';
  import { recentFiles } from '../stores/recentFiles.svelte';
  import { settings } from '../stores/settings.svelte';

  let open = $state(false);
  let query = $state('');
  let active = $state(0);
  let inputEl = $state<HTMLInputElement | null>(null);
  let listEl = $state<HTMLDivElement | null>(null);
  let restoreFocus: HTMLElement | null = null;

  const entries = $derived<PaletteEntry[]>([
    ...NAV_PAGES.map((page) => ({
      id: `page:${page.id}`,
      group: 'page' as const,
      label: page.label,
      keywords: page.id,
    })),
    { id: 'page:settings', group: 'page' as const, label: '设置', keywords: 'settings' },
    { id: 'action:new-note', group: 'action' as const, label: '新建笔记', keywords: 'note new' },
    { id: 'action:pair', group: 'action' as const, label: '生成配对码', keywords: 'pair remote' },
    {
      id: 'action:diagnostics',
      group: 'action' as const,
      label: '打开诊断',
      keywords: 'diagnostics',
    },
    ...recentFiles.items.map((file) => ({
      id: `recent:${file.path}`,
      group: 'recent' as const,
      label: file.name,
      hint: file.path,
    })),
  ]);
  const filtered = $derived(filterEntries(entries, query));

  // 结果集收缩时把选中项夹回合法区间。
  $effect(() => {
    active = clampIndex(active, filtered.length);
  });

  // 选中项滚动可见。
  $effect(() => {
    if (!open || !listEl) return;
    listEl.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: 'nearest' });
  });

  function show(): void {
    restoreFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    open = true;
    query = '';
    active = 0;
    void tick().then(() => inputEl?.focus());
  }

  function close(): void {
    open = false;
    restoreFocus?.focus();
    restoreFocus = null;
  }

  function onWindowKey(event: KeyboardEvent): void {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      if (open) close();
      else show();
    }
  }

  function run(entry: PaletteEntry | undefined): void {
    if (!entry) return;
    if (entry.id.startsWith('page:')) {
      nav.go(entry.id.slice(5) as PageId);
    } else if (entry.id === 'action:new-note') {
      paletteIntents.requestNotesCreate();
      nav.go('notes');
    } else if (entry.id === 'action:pair') {
      // 已配置服务器走服务器配对码，否则局域网配对。
      paletteIntents.requestRemotePair(settings.current?.server.url ? 'server' : 'lan');
      nav.go('remote');
    } else if (entry.id === 'action:diagnostics') {
      nav.go('diagnostics');
    } else if (entry.id.startsWith('recent:')) {
      openAbsolutePath(entry.id.slice(7));
    }
    close();
  }

  function onDialogKey(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      close();
    } else if (event.key === 'Tab') {
      // 焦点陷阱：输入框是唯一可聚焦元素。
      event.preventDefault();
      inputEl?.focus();
    } else if (event.key === 'ArrowDown') {
      event.preventDefault();
      active = nextIndex(active, 1, filtered.length);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      active = nextIndex(active, -1, filtered.length);
    } else if (event.key === 'Enter') {
      event.preventDefault();
      run(filtered[active]);
    }
  }
</script>

<svelte:window onkeydown={onWindowKey} />

{#if open}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- 键盘只在内层 dialog 绑一次（D1）：遮罩层不再重复绑 onkeydown，
       否则按键冒泡 dialog→遮罩双触发 onDialogKey（↑↓ 移 2 步、Enter 执行 2 次）。
       不 stopPropagation，保留 Ctrl+K 冒泡到 window 以便再次唤起/关闭。 -->
  <div
    class="fixed inset-0 z-50 bg-black/40"
    onclick={close}
    data-testid="command-palette"
  >
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="mx-auto mt-[15vh] w-[36rem] max-w-[90vw] overflow-hidden rounded-qx-lg border border-line bg-surface shadow-qx-2"
      role="dialog"
      aria-modal="true"
      aria-label="命令面板"
      onclick={(event) => event.stopPropagation()}
      onkeydown={onDialogKey}
    >
      <div class="flex items-center gap-qx-2 border-b border-line px-qx-3">
        <svg
          class="h-4 w-4 shrink-0 text-muted"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
          stroke-linecap="round"
          aria-hidden="true"
        >
          <path d="M11 4a7 7 0 100 14 7 7 0 000-14zM20 20l-4-4" />
        </svg>
        <input
          bind:this={inputEl}
          bind:value={query}
          class="h-11 w-full bg-transparent text-qx-base outline-none placeholder:text-muted"
          placeholder="跳转功能页、执行动作、打开最近文件"
          role="combobox"
          aria-expanded="true"
          aria-controls="qx-palette-list"
          aria-activedescendant={filtered.length > 0 ? `qx-palette-opt-${active}` : undefined}
          aria-label="命令面板搜索"
          data-testid="command-palette-input"
        />
      </div>
      <div bind:this={listEl} id="qx-palette-list" role="listbox" class="max-h-[50vh] overflow-y-auto p-qx-1">
        {#if filtered.length === 0}
          <p class="px-qx-3 py-qx-4 text-qx-sm text-muted">无匹配项</p>
        {:else}
          {#each filtered as entry, index (entry.id)}
            {#if index === 0 || filtered[index - 1]?.group !== entry.group}
              <p class="px-qx-2 pb-qx-1 pt-qx-2 text-qx-xs text-muted">
                {GROUP_LABELS[entry.group]}
              </p>
            {/if}
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div
              id="qx-palette-opt-{index}"
              data-index={index}
              role="option"
              aria-selected={index === active}
              class="flex cursor-pointer items-baseline gap-qx-2 rounded-qx-md px-qx-2 py-qx-1 {index === active
                ? 'bg-accent-soft text-fg'
                : 'text-fg'}"
              onmousedown={(event) => event.preventDefault()}
              onclick={() => run(entry)}
              onmousemove={() => (active = index)}
            >
              <span class="shrink-0 text-qx-sm">{entry.label}</span>
              {#if entry.hint}
                <span class="truncate font-mono text-qx-xs text-muted">{entry.hint}</span>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
      <p class="border-t border-line px-qx-3 py-qx-1 text-qx-xs text-muted">
        ↑↓ 选择 · Enter 执行 · Esc 关闭
      </p>
    </div>
  </div>
{/if}
