<script lang="ts">
  /**
   * 笔记页（M5 · B1 0.3）：三栏 列表 | 编辑 | 并排预览（可折叠、窄窗自动隐藏）。
   * 纯文件库（ADR-006）；保存走原子写；删除入 .trash 可救（回收站视图）。
   * 编辑器工具栏 + 快捷键、全文检索（title+tags+body）、冲突副本左右对照合并。
   * frontmatter 由 Rust 拼装（notes_save 收结构化 title/tags）；自动保存
   * （1.5s 防抖+失焦+Ctrl+S）；对话框组件化（去 window.prompt/confirm）。
   */
  import { onMount, tick } from 'svelte';
  import { marked } from 'marked';
  import { call } from '../../lib/ipc';
  import type {
    BridgeStatus,
    NoteContent,
    NoteMeta,
    NoteSaveResult,
    NoteSearchHit,
  } from '../../lib/ipc/contract';
  import { settings } from '../../stores/settings.svelte';
  import { harness } from '../../stores/harness.svelte';
  import { theme } from '../../stores/theme.svelte';
  import { toast } from '../../stores/toast.svelte';
  import { paletteIntents } from '../../lib/commandPalette/intents.svelte';
  import ConfirmDialog from '../../components/ConfirmDialog.svelte';
  import PromptDialog from '../../components/PromptDialog.svelte';
  import NoteEditor from './NoteEditor.svelte';
  import EditorToolbar from '../../lib/notes/EditorToolbar.svelte';
  import ConflictMerge from '../../lib/notes/ConflictMerge.svelte';
  import TrashView from '../../lib/notes/TrashView.svelte';
  import { isConflict, parseConflict, conflictBadge } from '../../lib/notes/conflict';
  import {
    countWords,
    cursorLabel,
    bytesToBase64,
    imageMime,
    isRelativeAsset,
  } from '../../lib/notes/text';
  import { AUTOSAVE_DEBOUNCE_MS, autosaveDecision, needsUnloadPrompt } from './autosave';
  import '../../lib/notes/tokens.css';

  let notes = $state<NoteMeta[]>([]);
  let filter = $state('');
  let activePath = $state<string | null>(null);
  let activeNote = $state<NoteContent | null>(null);
  let dirty = $state(false);
  let saving = $state(false);
  let errorText = $state('');
  let editor: NoteEditor | null = $state(null);
  // 结构化元数据编辑（frontmatter 的 UI 形态，用户不手写 YAML）。
  let editTitle = $state('');
  let editTags = $state('');

  // ---- 全文检索（Rust notes_search：title+tags+body，本地 IPC） ----
  let searchHits = $state<NoteSearchHit[] | null>(null);
  let searching = $state(false);
  let searchTimer: ReturnType<typeof setTimeout> | null = null;

  // ---- 并排预览（可折叠 + 窄窗自动隐藏 + 可拖分隔条） ----
  let previewOpen = $state(true);
  let narrow = $state(false);
  let previewWidth = $state(380);
  let resolvedHtml = $state('');
  let previewVersion = 0;

  // ---- 光标 / 字数（底部状态条） ----
  let cursorLine = $state(1);
  let cursorCol = $state(1);

  // ---- 图片插入（工具栏按钮走隐藏 file input；粘贴/拖拽走编辑器） ----
  let imageInput: HTMLInputElement | null = $state(null);

  // ---- 回收站 / 冲突合并 ----
  let trashOpen = $state(false);
  let conflictOpen = $state(false);
  let conflictNote = $state<NoteMeta | null>(null);

  // ---- 对话框状态 ----
  let createOpen = $state(false);
  let removeOpen = $state(false);
  let discardOpen = $state(false);
  let saveAsTitleOpen = $state(false);

  // 命令面板「新建笔记」动作（B3 任务 3）：切到本页时消费意图，打开新建对话框。
  $effect(() => {
    if (paletteIntents.consumeNotesCreate()) createOpen = true;
  });

  // ---- 笔记桥（qx-bridge：agent 工具 + AI 整理的通道） ----
  let bridge = $state<BridgeStatus | null>(null);
  let bridgeBusy = $state(false);
  let bridgeError = $state('');

  const bridgeHealthy = $derived(
    bridge !== null && bridge.deployed && bridge.patchEntry && bridge.vaultMatch,
  );
  const bridgeRestartMeaningful = $derived(
    bridge !== null && bridge.deployed && bridge.dshRunning && !harness.restarting,
  );

  async function refreshBridge(): Promise<void> {
    try {
      bridge = await call<BridgeStatus>('bridge_status');
    } catch {
      bridge = null;
    }
  }

  async function deployBridge(): Promise<void> {
    bridgeBusy = true;
    bridgeError = '';
    try {
      bridge = await call<BridgeStatus>('bridge_deploy');
    } catch (error) {
      bridgeError = error instanceof Error ? error.message : String(error);
    } finally {
      bridgeBusy = false;
    }
  }

  /** DSH 在跑时部署完需要重启才加载；重启完回读桥状态。 */
  async function restartForBridge(): Promise<void> {
    bridgeError = '';
    try {
      await harness.restart();
      await refreshBridge();
    } catch (error) {
      bridgeError = error instanceof Error ? error.message : String(error);
    }
  }

  // ---- AI 整理（M6：经 qx-bridge 的 /qx/notes/organize） ----
  let organizing = $state(false);
  let organizeOpen = $state(false);
  let organizeInstruction = $state('');
  let organizeResult = $state('');
  let organizeError = $state('');
  const dshProxyBase = $derived(harness.status.phase === 'ready' ? harness.proxyUrl : '');

  const vault = $derived(settings.current?.notes.vaultDir ?? '');
  const dark = $derived(theme.resolved === 'dark');
  const wordCount = $derived(activeNote ? countWords(activeNote.body) : 0);
  const previewHtml = $derived(
    activeNote ? (marked.parse(activeNote.body, { async: false }) as string) : '',
  );
  // 预览态：宽窗 = 右栏并排；窄窗 = 整页切换（右栏自动隐藏）。
  const editorHidden = $derived(narrow && previewOpen);
  const sidePreview = $derived(!narrow && previewOpen);
  const fullPreview = $derived(narrow && previewOpen);

  // 库目录就绪（或首次初始化）后拉清单。
  $effect(() => {
    if (vault) {
      void refresh();
      void refreshBridge();
    }
  });

  // 外部变更感知（轻量）：窗口重获焦点时静默刷新清单，不做 watcher。
  $effect(() => {
    if (!vault) return;
    const onFocus = (): void => {
      void refresh();
    };
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  });

  // 窄窗判定（右栏自动隐藏）。
  $effect(() => {
    const mq = window.matchMedia('(max-width: 1100px)');
    narrow = mq.matches;
    const onChange = (event: MediaQueryListEvent): void => {
      narrow = event.matches;
    };
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  });

  // 全文检索：输入防抖 200ms 走 Rust；空查询回到清单。
  $effect(() => {
    const query = filter.trim();
    if (searchTimer !== null) clearTimeout(searchTimer);
    if (!query) {
      searchHits = null;
      searching = false;
      return;
    }
    searching = true;
    searchTimer = setTimeout(() => void runSearch(query), 200);
    return () => {
      if (searchTimer !== null) clearTimeout(searchTimer);
    };
  });

  async function runSearch(query: string): Promise<void> {
    try {
      const hits = await call<NoteSearchHit[]>('notes_search', { vault, query });
      if (filter.trim() === query) searchHits = hits;
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
    searching = false;
  }

  // 预览图解析：相对路径 assets/ 走 notes_read_asset → data: URL（CSP 允许）。
  // assetProtocol scope 不含 vault，故不用 convertFileSrc。版本号防切篇竞态。
  $effect(() => {
    const html = previewHtml;
    const v = vault;
    const version = ++previewVersion;
    if (!html) {
      resolvedHtml = '';
      return;
    }
    const doc = new DOMParser().parseFromString(html, 'text/html');
    const imgs = Array.from(doc.querySelectorAll('img[src]')).filter((img) =>
      isRelativeAsset(img.getAttribute('src') ?? ''),
    );
    if (imgs.length === 0) {
      resolvedHtml = html;
      return;
    }
    void (async () => {
      for (const img of imgs) {
        const src = img.getAttribute('src') ?? '';
        try {
          const bytes = await call<number[]>('notes_read_asset', { vault: v, path: src });
          if (version !== previewVersion) return;
          img.setAttribute(
            'src',
            `data:${imageMime(src)};base64,${bytesToBase64(Uint8Array.from(bytes))}`,
          );
        } catch {
          // 缺图保留原 src，不阻断预览。
        }
      }
      if (version === previewVersion) resolvedHtml = doc.body.innerHTML;
    })();
  });

  // 自动保存：Ctrl+S 手动兜底。保存中按 Ctrl+S 也排一次，不静默吞掉。
  function onKeydown(event: KeyboardEvent): void {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
      event.preventDefault();
      if (dirty && !saving) void save();
      else if (dirty) scheduleSave();
    }
  }

  let saveTimer: ReturnType<typeof setTimeout> | null = null;

  onMount(() => {
    const onBeforeUnload = (event: BeforeUnloadEvent): void => {
      if (needsUnloadPrompt({ dirty, saving, hasActive: activeNote !== null })) {
        event.preventDefault();
        event.returnValue = '';
      }
    };
    window.addEventListener('beforeunload', onBeforeUnload);
    return () => {
      if (saveTimer !== null) clearTimeout(saveTimer);
      window.removeEventListener('beforeunload', onBeforeUnload);
      if (dirty && !saving) void save();
    };
  });

  function markDirty(): void {
    dirty = true;
    if (saveTimer !== null) clearTimeout(saveTimer);
    scheduleSave();
  }

  function scheduleSave(): void {
    if (saveTimer !== null) clearTimeout(saveTimer);
    saveTimer = setTimeout(() => {
      saveTimer = null;
      void tickAutosave();
    }, AUTOSAVE_DEBOUNCE_MS);
  }

  async function tickAutosave(): Promise<void> {
    const decision = autosaveDecision({ dirty, saving, hasActive: activeNote !== null });
    switch (decision.kind) {
      case 'save':
        await save();
        return;
      case 'retry':
        scheduleSave();
        return;
      case 'idle':
        return;
    }
  }

  async function initVault(): Promise<void> {
    errorText = '';
    try {
      const dir = await call<string>('notes_init', { vault: null });
      await settings.update({ notes: { vaultDir: dir } });
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  async function refresh(): Promise<void> {
    try {
      notes = await call<NoteMeta[]>('notes_list', { vault });
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  function parseTags(raw: string): string[] {
    return raw
      .split(/[,，]/)
      .map((tag) => tag.trim())
      .filter(Boolean);
  }

  async function open(note: NoteMeta, force = false): Promise<void> {
    if (dirty && !force) {
      pendingOpen = note;
      discardOpen = true;
      return;
    }
    errorText = '';
    try {
      const content = await call<NoteContent>('notes_read', { vault, path: note.path });
      activeNote = content;
      activePath = note.path;
      editTitle = content.meta.title;
      editTags = content.meta.tags.join(', ');
      dirty = false;
      await tick();
      editor?.focus();
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  let pendingOpen: NoteMeta | null = null;

  function confirmDiscard(): void {
    const note = pendingOpen;
    pendingOpen = null;
    dirty = false;
    if (note) void open(note, true);
  }

  async function save(): Promise<void> {
    if (!activeNote || saving) return;
    saving = true;
    errorText = '';
    try {
      const result = await call<NoteSaveResult>('notes_save', {
        vault,
        path: activeNote.meta.path,
        title: editTitle.trim() || activeNote.meta.title,
        tags: parseTags(editTags),
        body: activeNote.body,
        expectedUpdated: activeNote.meta.updated,
      });
      if (result.outcome === 'conflict') {
        // 用户编辑已在冲突副本里，绝不丢数据；编辑器载入磁盘现内容，并给出合并入口。
        activeNote = result.current;
        activePath = result.current.meta.path;
        editTitle = result.current.meta.title;
        editTags = result.current.meta.tags.join(', ');
        dirty = false;
        await refresh();
        const copy = notes.find((note) => note.path === result.backupPath);
        if (copy) {
          conflictNote = copy;
          conflictOpen = true;
          toast.show('保存冲突：你的编辑已存入副本，请核对合并', undefined, 6000, 'warning');
        } else {
          errorText = `笔记已被其它程序修改，你的编辑已保存到副本「${result.backupPath}」。`;
        }
        return;
      }
      const meta = result.meta;
      activeNote = { ...activeNote, meta };
      editTitle = meta.title;
      editTags = meta.tags.join(', ');
      dirty = false;
      await refresh();
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    } finally {
      saving = false;
    }
  }

  async function create(title: string): Promise<void> {
    errorText = '';
    try {
      const meta = await call<NoteMeta>('notes_create', { vault, title });
      await refresh();
      await open(meta, true);
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  async function remove(): Promise<void> {
    if (!activeNote) return;
    errorText = '';
    try {
      await call('notes_delete', { vault, path: activeNote.meta.path });
      activeNote = null;
      activePath = null;
      dirty = false;
      await refresh();
      toast.show('已移入回收站', undefined, 4000, 'info');
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  // ---- 图片上传（工具栏按钮 / 粘贴 / 拖拽共用） ----
  async function uploadImage(file: File): Promise<string> {
    try {
      const buf = await file.arrayBuffer();
      const bytes = Array.from(new Uint8Array(buf));
      return await call<string>('notes_save_asset', { vault, name: file.name, bytes });
    } catch (error) {
      toast.show(error instanceof Error ? error.message : '图片上传失败', undefined, 5000, 'error');
      throw error;
    }
  }

  async function onImagePick(event: Event): Promise<void> {
    const input = event.currentTarget as HTMLInputElement;
    const files = Array.from(input.files ?? []).filter((file) => file.type.startsWith('image/'));
    input.value = '';
    for (const file of files) {
      try {
        const rel = await uploadImage(file);
        editor?.insertImage(rel, file.name.replace(/\.[^.]+$/, ''));
      } catch {
        // 提示已在 uploadImage 内给出。
      }
    }
  }

  // ---- 冲突合并入口 ----
  function openConflict(note: NoteMeta): void {
    conflictNote = note;
    conflictOpen = true;
  }

  function onConflictResolved(): void {
    const info = conflictNote ? parseConflict(conflictNote.path) : null;
    void refresh();
    if (info && activePath === info.originalPath && activeNote) {
      void open(activeNote.meta, true);
    }
  }

  function hitToMeta(hit: NoteSearchHit): NoteMeta {
    return {
      path: hit.path,
      title: hit.title,
      tags: hit.tags,
      excerpt: hit.snippet,
      updated: hit.updated,
      size: 0,
    };
  }

  function onListClick(note: NoteMeta): void {
    if (isConflict(note.path)) openConflict(note);
    else void open(note);
  }

  // ---- 预览分隔条拖动 ----
  function onDividerDown(event: PointerEvent): void {
    event.preventDefault();
    const startX = event.clientX;
    const startWidth = previewWidth;
    const onMove = (move: PointerEvent): void => {
      previewWidth = Math.min(680, Math.max(240, startWidth - (move.clientX - startX)));
    };
    const onUp = (): void => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
  }

  function formatDate(stamp: number): string {
    const date = new Date(stamp);
    return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(
      date.getDate(),
    ).padStart(2, '0')}`;
  }

  function formatRelative(stamp: number): string {
    const diff = Date.now() - stamp;
    const minute = 60_000;
    const hour = 3_600_000;
    const day = 86_400_000;
    if (diff < minute) return '刚刚';
    if (diff < hour) return `${Math.floor(diff / minute)} 分钟前`;
    if (diff < day) return `${Math.floor(diff / hour)} 小时前`;
    if (diff < 7 * day) return `${Math.floor(diff / day)} 天前`;
    return formatDate(stamp);
  }

  async function runOrganize(): Promise<void> {
    if (!organizeInstruction.trim()) {
      organizeError = '先写整理指令';
      return;
    }
    organizing = true;
    organizeError = '';
    organizeResult = '';
    try {
      const response = await fetch(`${dshProxyBase}/qx/notes/organize`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ instruction: organizeInstruction.trim(), paths: null }),
      });
      const payload = (await response.json()) as { ok: boolean; result?: string; error?: string };
      if (!payload.ok) throw new Error(payload.error ?? `HTTP ${response.status}`);
      organizeResult = payload.result ?? '';
    } catch (error) {
      organizeError = error instanceof Error ? error.message : String(error);
    } finally {
      organizing = false;
    }
  }

  async function saveOrganizeAsNote(title: string): Promise<void> {
    if (!organizeResult.trim()) return;
    try {
      const meta = await call<NoteMeta>('notes_create', { vault, title });
      const result = await call<NoteSaveResult>('notes_save', {
        vault,
        path: meta.path,
        title,
        tags: ['ai-整理'],
        body: organizeResult,
        expectedUpdated: meta.updated,
      });
      if (result.outcome === 'conflict') {
        organizeError = `整理结果与磁盘内容冲突，已保存到副本「${result.backupPath}」`;
        return;
      }
      await refresh();
      organizeOpen = false;
      organizeResult = '';
      organizeInstruction = '';
    } catch (error) {
      organizeError = error instanceof Error ? error.message : String(error);
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

<section class="flex h-full min-h-0 flex-col">
  {#if !vault}
    <div class="flex h-full w-full flex-col items-center justify-center gap-3">
      <span
        class="qx-grad grid size-14 place-items-center rounded-2xl text-white shadow-lg shadow-accent/30"
        aria-hidden="true"
      >
        <svg
          viewBox="0 0 24 24"
          class="size-7"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
        >
          <path
            d="M7 3h10a2 2 0 012 2v14a2 2 0 01-2 2H7a2 2 0 01-2-2V5a2 2 0 012-2zM9 8h6M9 12h6M9 16h4"
          />
        </svg>
      </span>
      <p class="text-sm text-muted">还没有笔记库（将创建在「文档\千寻笔记」）</p>
      <button class="qx-btn qx-btn-primary qx-btn-md" onclick={() => void initVault()}>
        初始化笔记库
      </button>
      {#if errorText}<p class="text-sm text-danger">{errorText}</p>{/if}
    </div>
  {:else}
    {#if !bridgeHealthy}
      <div class="flex shrink-0 items-center gap-3 border-b border-line bg-surface px-4 py-2">
        <p class="min-w-0 flex-1 truncate text-xs">
          <span class="font-medium">笔记桥未就绪</span>
          <span class="ml-2 text-muted">
            {bridge === null
              ? '检查中…'
              : !bridge.deployed
                ? '插件文件未部署'
                : !bridge.patchEntry
                  ? '装配条目未写入'
                  : '笔记库配置不一致'}
          </span>
          {#if bridgeError}<span class="ml-2 text-danger">{bridgeError}</span>{/if}
        </p>
        <button
          class="qx-btn qx-btn-primary qx-btn-sm"
          disabled={bridgeBusy}
          onclick={() => void deployBridge()}
        >
          {bridgeBusy ? '部署中…' : '部署'}
        </button>
        {#if bridgeRestartMeaningful}
          <button
            class="shrink-0 rounded-md border border-line px-2.5 py-1 text-xs hover:bg-accent-soft disabled:opacity-40"
            disabled={harness.restarting}
            onclick={() => void restartForBridge()}
          >
            {harness.restarting ? '重启中…' : '重启 DSH 生效'}
          </button>
        {/if}
      </div>
    {/if}
    <div class="flex min-h-0 flex-1">
      <!-- 左栏：列表 + 全文检索 + 回收站入口 -->
      <aside class="flex w-64 shrink-0 flex-col border-r border-line">
        <div class="flex items-center gap-2 border-b border-line p-2">
          <input
            class="qx-input min-w-0 flex-1 rounded-md py-1"
            type="search"
            placeholder="全文搜索"
            bind:value={filter}
          />
          <button
            class="qx-btn qx-btn-primary size-7 shrink-0 rounded-md p-0"
            title="新建笔记"
            onclick={() => (createOpen = true)}
          >
            <svg
              viewBox="0 0 24 24"
              class="size-4"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              aria-hidden="true"
            >
              <path d="M12 5v14M5 12h14" />
            </svg>
          </button>
        </div>
        <div class="flex items-center justify-between px-2 py-1 text-xs text-muted">
          <span>{searchHits !== null ? `${searchHits.length} 条结果` : `${notes.length} 篇`}</span>
          <button
            class="qx-btn qx-btn-ghost rounded px-1.5 py-0.5 text-xs"
            onclick={() => (trashOpen = true)}
          >
            回收站
          </button>
        </div>
        <ul class="min-h-0 flex-1 overflow-y-auto p-1.5">
          {#if searching}
            <li class="px-2.5 py-2 text-xs text-muted">搜索中…</li>
          {:else if searchHits !== null}
            {#each searchHits as hit (hit.path)}
              <li>
                <button
                  class="w-full rounded-lg px-2.5 py-2 text-left transition-colors outline-none hover:bg-accent-soft/60 focus-visible:ring-2 focus-visible:ring-accent/50 {activePath ===
                  hit.path
                    ? 'bg-accent-soft'
                    : ''}"
                  onclick={() => onListClick(hitToMeta(hit))}
                >
                  <p class="flex items-center gap-1.5 truncate text-sm {activePath === hit.path ? 'font-medium' : ''}">
                    <span class="truncate">{hit.title}</span>
                    {#if isConflict(hit.path)}
                      <span class="shrink-0 rounded bg-warning/15 px-1 text-[10px] text-warning">{conflictBadge(parseConflict(hit.path)?.kind ?? 'local')}</span>
                    {/if}
                  </p>
                  <p class="mt-0.5 truncate text-xs text-muted">{hit.snippet}</p>
                  <p class="mt-1 text-xs text-muted">
                    <span class="rounded bg-accent-soft px-1">{hit.field === 'title' ? '标题' : hit.field === 'tags' ? '标签' : '正文'}</span>
                    <span class="ml-2 tabular-nums">{formatRelative(hit.updated)}</span>
                  </p>
                </button>
              </li>
            {/each}
            {#if searchHits.length === 0}
              <li class="px-2.5 py-6 text-center text-xs text-muted">无匹配</li>
            {/if}
          {:else}
            {#each notes as note (note.path)}
              <li>
                <button
                  class="w-full rounded-lg px-2.5 py-2 text-left transition-colors outline-none hover:bg-accent-soft/60 focus-visible:ring-2 focus-visible:ring-accent/50 {activePath ===
                  note.path
                    ? 'bg-accent-soft'
                    : ''}"
                  onclick={() => onListClick(note)}
                >
                  <p class="flex items-center gap-1.5 truncate text-sm {activePath === note.path ? 'font-medium' : ''}">
                    <span class="truncate">{note.title}</span>
                    {#if isConflict(note.path)}
                      <span class="shrink-0 rounded bg-warning/15 px-1 text-[10px] text-warning">{conflictBadge(parseConflict(note.path)?.kind ?? 'local')}</span>
                    {/if}
                  </p>
                  <p class="mt-0.5 truncate text-xs text-muted">{note.excerpt}</p>
                  <p class="mt-1 flex items-center gap-2 text-xs text-muted">
                    <span class="tabular-nums">{formatRelative(note.updated)}</span>
                    {#each note.tags.slice(0, 3) as tag (tag)}
                      <span class="rounded bg-accent-soft px-1 text-muted">{tag}</span>
                    {/each}
                  </p>
                </button>
              </li>
            {/each}
            {#if notes.length === 0}
              <li class="px-2.5 py-6 text-center text-xs text-muted">
                还没有笔记
                <button class="qx-btn qx-btn-soft mt-2 rounded-md px-2 py-1 text-xs" onclick={() => (createOpen = true)}>新建</button>
              </li>
            {/if}
          {/if}
        </ul>
      </aside>

      <!-- 中栏：编辑（工具栏 + 编辑器 + 状态条）；右栏：并排预览 -->
      <div class="flex min-w-0 flex-1 flex-col">
        <div class="flex items-center gap-1 border-b border-line bg-surface px-3 py-1.5 text-xs">
          <span class="min-w-0 truncate text-muted">{activeNote?.meta.path ?? '未选择笔记'}</span>
          <span class="ml-auto flex shrink-0 items-center gap-1">
            <button
              class="qx-btn qx-btn-ghost rounded-md px-2 py-1 text-xs"
              disabled={!activeNote || saving}
              onclick={() => void save()}
            >
              保存
            </button>
            <button
              class="qx-btn qx-btn-ghost rounded-md px-2 py-1 text-xs"
              disabled={!activeNote}
              onclick={() => (previewOpen = !previewOpen)}
            >
              {previewOpen ? (narrow ? '编辑' : '隐藏预览') : '预览'}
            </button>
            <button
              class="qx-btn rounded-md px-2 py-1 text-xs text-danger hover:bg-danger/10"
              disabled={!activeNote}
              onclick={() => (removeOpen = true)}
            >
              删除
            </button>
          </span>
        </div>
        {#if activeNote}
          <div class="flex items-center gap-2 border-b border-line bg-surface px-3 py-1.5">
            <input
              class="min-w-0 flex-1 rounded-md border border-transparent bg-transparent px-1.5 py-1 text-sm font-medium outline-none focus:border-line"
              placeholder="标题"
              bind:value={editTitle}
              oninput={markDirty}
            />
            <input
              class="w-64 shrink-0 rounded-md border border-transparent bg-transparent px-1.5 py-1 text-xs outline-none focus:border-line"
              placeholder="标签（逗号分隔）"
              bind:value={editTags}
              oninput={markDirty}
            />
          </div>
        {/if}
        {#if organizeOpen}
          <div class="flex shrink-0 flex-col gap-2 border-b border-line bg-surface px-3 py-2">
            <div class="flex items-center gap-2">
              <input
                class="qx-input min-w-0 flex-1 rounded-md bg-bg py-1 text-xs"
                type="text"
                placeholder="整理指令，如：合并重复条目成一篇清单"
                bind:value={organizeInstruction}
              />
              <button
                class="qx-btn qx-btn-primary rounded-md px-2.5 py-1 text-xs"
                disabled={organizing || !dshProxyBase}
                onclick={() => void runOrganize()}
              >
                {organizing ? '生成中…' : '生成'}
              </button>
              {#if organizeResult}
                <button
                  class="qx-btn qx-btn-outline rounded-md px-2.5 py-1 text-xs"
                  onclick={() => (saveAsTitleOpen = true)}
                >
                  存为笔记
                </button>
              {/if}
              <button
                class="qx-btn qx-btn-ghost rounded-md px-2 py-1 text-xs"
                onclick={() => (organizeOpen = false)}
              >
                收起
              </button>
            </div>
            {#if !dshProxyBase}
              <p class="text-xs text-muted">需先启动 DSH 并部署笔记桥。</p>
            {/if}
            {#if organizeError}<p class="text-xs text-danger">{organizeError}</p>{/if}
            {#if organizeResult}
              <textarea
                class="h-40 resize-y rounded-md border border-line bg-bg px-2 py-1 font-mono text-xs leading-relaxed"
                readonly>{organizeResult}</textarea
              >
            {/if}
          </div>
        {/if}
        {#if activeNote}
          <EditorToolbar
            disabled={!activeNote}
            {organizing}
            onAction={(action) => editor?.command(action)}
            onImage={() => imageInput?.click()}
            onOrganize={() => {
              organizeOpen = !organizeOpen;
              organizeError = '';
            }}
          />
          <input
            type="file"
            accept="image/*"
            multiple
            class="hidden"
            bind:this={imageInput}
            onchange={(event) => void onImagePick(event)}
          />
          <div class="flex min-h-0 flex-1">
            <!-- 编辑器容器常驻 DOM（hidden 切换）：预览来回切不销毁 CodeMirror。 -->
            <div class="min-w-0 flex-1 overflow-hidden {editorHidden ? 'hidden' : ''}">
              <NoteEditor
                bind:this={editor}
                doc={activeNote.body}
                {dark}
                {uploadImage}
                onCursor={(line, col) => {
                  cursorLine = line;
                  cursorCol = col;
                }}
                onDocChange={(next) => {
                  if (activeNote && next !== activeNote.body) {
                    activeNote = { ...activeNote, body: next };
                    markDirty();
                  }
                }}
              />
            </div>
            {#if sidePreview}
              <div
                class="w-1 shrink-0 cursor-col-resize bg-line hover:bg-accent"
                role="separator"
                aria-orientation="vertical"
                aria-label="调整预览宽度"
                onpointerdown={onDividerDown}
              ></div>
              <div
                class="prose-notes shrink-0 overflow-y-auto p-[var(--qx-space-5)]"
                style="width: {previewWidth}px"
              >
                <!-- 个人笔记库，内容全部自产，无第三方注入面：豁免 XSS lint -->
                <!-- eslint-disable-next-line svelte/no-at-html-tags -->
                {@html resolvedHtml}
              </div>
            {/if}
            {#if fullPreview}
              <div class="prose-notes min-h-0 flex-1 overflow-y-auto p-[var(--qx-space-5)]">
                <!-- eslint-disable-next-line svelte/no-at-html-tags -->
                {@html resolvedHtml}
              </div>
            {/if}
          </div>
          <div class="flex shrink-0 items-center gap-3 border-t border-line bg-surface px-3 py-1 text-xs text-muted">
            <span class="tabular-nums">{wordCount} 字</span>
            <span class="tabular-nums">{cursorLabel(cursorLine, cursorCol)}</span>
            <span class="ml-auto {dirty ? 'text-accent' : ''}">
              {saving ? '保存中…' : dirty ? '未保存' : '已保存'}
            </span>
          </div>
        {:else}
          <div class="flex flex-1 items-center justify-center text-sm text-muted">
            左侧选择或新建一篇笔记
          </div>
        {/if}
        {#if errorText}<p class="border-t border-line px-3 py-1.5 text-xs text-danger">
            {errorText}
          </p>{/if}
      </div>
    </div>
  {/if}
</section>

<PromptDialog
  open={createOpen}
  title="新建笔记"
  label="标题"
  placeholder="如：Rust 生命周期速记"
  confirmLabel="创建"
  onconfirm={(title) => {
    createOpen = false;
    void create(title);
  }}
  oncancel={() => (createOpen = false)}
/>

<PromptDialog
  open={saveAsTitleOpen}
  title="存为笔记"
  label="标题"
  initialValue="AI 整理稿"
  confirmLabel="保存"
  onconfirm={(title) => {
    saveAsTitleOpen = false;
    void saveOrganizeAsNote(title);
  }}
  oncancel={() => (saveAsTitleOpen = false)}
/>

<ConfirmDialog
  open={removeOpen}
  title="删除笔记"
  message={activeNote ? `删除「${editTitle || activeNote.meta.title}」？（移入回收站可找回）` : ''}
  confirmLabel="删除"
  danger
  onconfirm={() => {
    removeOpen = false;
    void remove();
  }}
  oncancel={() => (removeOpen = false)}
/>

<ConfirmDialog
  open={discardOpen}
  title="未保存的修改"
  message="当前笔记有未保存的修改，切换将丢弃。继续？"
  confirmLabel="丢弃并切换"
  danger
  onconfirm={() => {
    discardOpen = false;
    confirmDiscard();
  }}
  oncancel={() => {
    discardOpen = false;
    pendingOpen = null;
  }}
/>

<ConflictMerge
  open={conflictOpen}
  {vault}
  conflict={conflictNote}
  onclose={() => {
    conflictOpen = false;
    conflictNote = null;
  }}
  onresolved={onConflictResolved}
/>

<TrashView
  open={trashOpen}
  {vault}
  onclose={() => (trashOpen = false)}
  onrestored={() => void refresh()}
/>

<style>
  /* 笔记预览的朴素排版（不引 tailwind typography，个人工具够用）。 */
  .prose-notes :global(h1) {
    font-size: 1.5rem;
    font-weight: 600;
    margin: 1rem 0 0.5rem;
  }
  .prose-notes :global(h2) {
    font-size: 1.25rem;
    font-weight: 600;
    margin: 1rem 0 0.5rem;
  }
  .prose-notes :global(h3) {
    font-size: 1.1rem;
    font-weight: 600;
    margin: 0.8rem 0 0.4rem;
  }
  .prose-notes :global(p) {
    margin: 0.5rem 0;
    line-height: 1.7;
  }
  .prose-notes :global(ul),
  .prose-notes :global(ol) {
    padding-left: 1.5rem;
    margin: 0.5rem 0;
  }
  .prose-notes :global(ul) {
    list-style: disc;
  }
  .prose-notes :global(ol) {
    list-style: decimal;
  }
  .prose-notes :global(code) {
    background: rgba(127, 127, 127, 0.15);
    border-radius: var(--qx-radius-sm);
    padding: 0.1rem 0.3rem;
    font-family: var(--qx-font-mono, 'Cascadia Mono', Consolas, monospace);
    font-size: 0.875em;
  }
  .prose-notes :global(pre) {
    background: rgba(127, 127, 127, 0.12);
    border-radius: var(--qx-radius-md);
    padding: 0.75rem 1rem;
    overflow-x: auto;
    margin: 0.6rem 0;
  }
  .prose-notes :global(pre code) {
    background: none;
    padding: 0;
  }
  .prose-notes :global(blockquote) {
    border-left: 3px solid rgba(127, 127, 127, 0.4);
    padding-left: 0.8rem;
    color: inherit;
    opacity: 0.8;
    margin: 0.5rem 0;
  }
  .prose-notes :global(a) {
    color: var(--qx-accent);
    text-decoration: underline;
  }
  .prose-notes :global(table) {
    border-collapse: collapse;
    margin: 0.6rem 0;
  }
  .prose-notes :global(th),
  .prose-notes :global(td) {
    border: 1px solid rgba(127, 127, 127, 0.35);
    padding: 0.3rem 0.6rem;
  }
  .prose-notes :global(img) {
    max-width: 100%;
  }
</style>