<script lang="ts">
  /**
   * 文件夹树（B4 契约⑤）：由笔记 folder 字段聚合的纯展示树。
   * 选择过滤 / 右键与 ⋯ 菜单（新建/重命名/删除）/ 笔记拖入移动。
   * 落盘动作全部回调给页面（改 folder 后正常 save+sync）。
   */
  import type { FolderNode } from './tree';
  import FolderTree from './FolderTree.svelte';

  let {
    node,
    selected,
    depth = 0,
    onselect,
    oncreate,
    onrename,
    ondelete,
    ondropNote,
  }: {
    node: FolderNode;
    selected: string;
    depth?: number;
    onselect: (path: string) => void;
    oncreate: (parent: string) => void;
    onrename: (path: string) => void;
    ondelete: (path: string) => void;
    ondropNote: (notePath: string, folder: string) => void;
  } = $props();

  let expanded = $state(true);
  let menu = $state<{ x: number; y: number } | null>(null);
  let dragOver = $state(false);

  const isRoot = $derived(node.path === '');
  const label = $derived(isRoot ? '全部笔记' : node.name);

  function openMenu(event: MouseEvent): void {
    event.preventDefault();
    menu = { x: event.clientX, y: event.clientY };
  }

  function pick(action: () => void): void {
    menu = null;
    action();
  }

  function onDrop(event: DragEvent): void {
    event.preventDefault();
    dragOver = false;
    const notePath = event.dataTransfer?.getData('text/qx-note');
    if (notePath) ondropNote(notePath, node.path);
  }
</script>

<svelte:window onclick={() => (menu = null)} />

<div>
  <div
    class="group flex items-center gap-1 rounded-md pr-1 text-sm {selected === node.path
      ? 'bg-accent-soft font-medium'
      : 'hover:bg-accent-soft/60'} {dragOver ? 'ring-1 ring-accent' : ''}"
    style="padding-left: {depth * 12 + 2}px"
    role="presentation"
    oncontextmenu={openMenu}
    ondragover={(event) => {
      event.preventDefault();
      dragOver = true;
    }}
    ondragleave={() => (dragOver = false)}
    ondrop={onDrop}
  >
    {#if node.children.length > 0}
      <button
        class="w-4 shrink-0 text-xs text-muted"
        aria-label={expanded ? '折叠' : '展开'}
        onclick={() => (expanded = !expanded)}
      >
        {expanded ? '▾' : '▸'}
      </button>
    {:else}
      <span class="w-4 shrink-0" aria-hidden="true"></span>
    {/if}
    <button
      class="min-w-0 flex-1 truncate py-1 text-left outline-none"
      onclick={() => onselect(node.path)}
    >
      {label}
    </button>
    <span class="shrink-0 text-xs tabular-nums text-muted">{node.total}</span>
    <button
      class="hidden shrink-0 rounded px-1 text-xs text-muted group-hover:block hover:text-fg"
      aria-label="文件夹操作"
      onclick={openMenu}
    >
      ⋯
    </button>
  </div>
  {#if expanded && node.children.length > 0}
    <div>
      {#each node.children as child (child.path)}
        <FolderTree
          node={child}
          {selected}
          depth={depth + 1}
          {onselect}
          {oncreate}
          {onrename}
          {ondelete}
          {ondropNote}
        />
      {/each}
    </div>
  {/if}
</div>

{#if menu}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="fixed z-50 min-w-32 rounded-md border border-line bg-surface py-1 shadow-lg"
    style="left: {menu.x}px; top: {menu.y}px"
    role="menu"
    tabindex="-1"
    aria-label="文件夹操作"
    onclick={(event) => event.stopPropagation()}
  >
    <button
      class="block w-full px-3 py-1 text-left text-xs hover:bg-accent-soft"
      role="menuitem"
      onclick={() => pick(() => oncreate(node.path))}
    >
      {isRoot ? '新建文件夹' : '新建子文件夹'}
    </button>
    {#if !isRoot}
      <button
        class="block w-full px-3 py-1 text-left text-xs hover:bg-accent-soft"
        role="menuitem"
        onclick={() => pick(() => onrename(node.path))}
      >
        重命名
      </button>
      <button
        class="block w-full px-3 py-1 text-left text-xs text-danger hover:bg-danger/10"
        role="menuitem"
        onclick={() => pick(() => ondelete(node.path))}
      >
        删除文件夹
      </button>
    {/if}
  </div>
{/if}