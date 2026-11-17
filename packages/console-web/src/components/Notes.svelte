<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import {
    api,
    ApiError,
    type Note,
    type NoteSummary,
    type NoteVersion,
    type NoteVersionFull,
  } from '../lib/api';
  import { relativeTime } from '../lib/fmt';
  import {
    blobRef,
    buildFolderTree,
    displayTitle,
    formatTags,
    insertText,
    isConflictBody,
    moveFolder,
    normalizeFolder,
    parseTags,
    prefixLines,
    resolveBlobRefs,
    wrapSelection,
    type EditResult,
    type FolderNode,
  } from '../lib/notes';
  import { startPolling } from '../lib/poll';
  import { toast } from '../lib/toast.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import PromptDialog from './PromptDialog.svelte';

  /** 笔记（docs/34 §1.3/§3.1）：写走与 PC/手机同一套 CAS，409 触发左右对照合并。
   *  B4：文件夹树 / 置顶 / 版本历史 / 回收站彻底删除 / qx-blob 图片引用。 */
  const POLL_MS = 5000;

  // ---- 列表 ----
  let notes = $state<NoteSummary[]>([]);
  let loaded = $state(false);
  let failure = $state('');
  let lastSync = $state(0);
  let q = $state('');
  let tagFilter = $state('');
  let folderFilter = $state('');
  let trash = $state(false);
  /** 标签选项取历次响应的并集：按标签过滤后下拉不会跟着缩水。 */
  let tagOptions = $state<string[]>([]);
  /** 服务端 folders 是权威；本地新建的空文件夹（还没有笔记）额外保留到会话结束。 */
  let folderOptions = $state<string[]>([]);
  let extraFolders = new SvelteSet<string>();
  let collapsed = new SvelteSet<string>();
  let searchTimer: ReturnType<typeof setTimeout> | undefined;

  const folderNodes = $derived(buildFolderTree([...folderOptions, ...extraFolders]));

  // ---- 编辑器 ----
  let editorOpen = $state(false);
  /** null = 新建（服务端分配 id）。 */
  let editingId = $state<string | null>(null);
  let baseRev = $state(0);
  let draftTitle = $state('');
  let draftBody = $state('');
  let draftTags = $state('');
  let draftFolder = $state('');
  let draftPinned = $state(false);
  let snapshot = $state({ title: '', body: '', tags: '', folder: '', pinned: false });
  let saving = $state(false);
  let preview = $state(false);
  let previewHtml = $state('');
  let selStart = $state(0);
  let selEnd = $state(0);
  let textarea = $state<HTMLTextAreaElement>();
  let fileInput = $state<HTMLInputElement>();
  let uploading = $state(false);

  // ---- 冲突 / 删除 / 放弃 / 彻底删除 ----
  let conflict = $state<Note | null>(null);
  let deleteTarget = $state<NoteSummary | null>(null);
  let deleting = $state(false);
  let hardTarget = $state<NoteSummary | null>(null);
  let hardDeleting = $state(false);
  let discardOpen = $state(false);
  let restoring = $state<string | null>(null);
  let pinning = $state<string | null>(null);

  // ---- 文件夹新建 / 重命名（移动）----
  let folderPrompt = $state<{ mode: 'create' | 'rename'; path: string; value: string } | null>(
    null,
  );
  let folderBusy = $state(false);

  // ---- 版本历史抽屉 ----
  let historyOpen = $state(false);
  let versions = $state<NoteVersion[]>([]);
  let historyLoading = $state(false);
  let selectedVersion = $state<NoteVersionFull | null>(null);
  let versionLoading = $state(false);
  let restoringVersion = $state(false);

  const dirty = $derived(
    draftTitle !== snapshot.title ||
      draftBody !== snapshot.body ||
      draftTags !== snapshot.tags ||
      draftFolder !== snapshot.folder ||
      draftPinned !== snapshot.pinned,
  );
  const liveSeconds = $derived(lastSync ? Math.floor((Date.now() - lastSync) / 1000) : 0);
  const filtering = $derived(q.trim() !== '' || tagFilter !== '');

  async function refresh(): Promise<void> {
    try {
      const page = await api.notes({
        q: q.trim(),
        tag: tagFilter,
        folder: folderFilter,
        includeDeleted: trash,
      });
      notes = page.notes;
      folderOptions = page.folders;
      const seen = new SvelteSet(tagOptions);
      for (const note of page.notes) for (const tag of note.tags) seen.add(tag);
      tagOptions = [...seen].sort();
      lastSync = Date.now();
      failure = '';
    } catch (cause) {
      failure = cause instanceof Error ? cause.message : '笔记列表读取失败';
    } finally {
      loaded = true;
    }
  }

  // 编辑时不轮询：避免后台刷新与草稿状态互相打架。
  // untrack：首拍同步读筛选状态不该变成 effect 依赖（筛选变更由处理器显式刷新）。
  $effect(() => {
    if (editorOpen) return;
    return startPolling(() => void untrack(refresh), POLL_MS);
  });

  // 预览开启时跟随正文更新；qx-blob 引用先解析为 blob URL（只改渲染，不改存储）。
  $effect(() => {
    if (!preview) return;
    const body = resolveBlobRefs(draftBody);
    void import('../lib/markdown').then(({ renderMarkdown }) => {
      previewHtml = renderMarkdown(body);
    });
  });

  function onSearchInput(value: string): void {
    q = value;
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => void refresh(), 300);
  }

  function clearFilters(): void {
    q = '';
    tagFilter = '';
    folderFilter = '';
    void refresh();
  }

  function toggleTrash(): void {
    trash = !trash;
    void refresh();
  }

  function selectFolder(path: string): void {
    folderFilter = path;
    void refresh();
  }

  function toggleCollapse(path: string): void {
    if (collapsed.has(path)) collapsed.delete(path);
    else collapsed.add(path);
  }

  // ---- 文件夹新建 / 重命名（契约7：移动=改 folder 字段后正常 PUT）----

  function openCreateFolder(parent: string): void {
    folderPrompt = { mode: 'create', path: parent, value: parent ? `${parent}/` : '' };
  }

  function openRenameFolder(path: string): void {
    folderPrompt = { mode: 'rename', path, value: path };
  }

  async function submitFolder(value: string): Promise<void> {
    if (!folderPrompt || folderBusy) return;
    const { mode, path } = folderPrompt;
    const target = normalizeFolder(value);
    if (!target) {
      toast('请输入文件夹名', 'fail');
      return;
    }
    if (mode === 'create') {
      extraFolders.add(target);
      folderPrompt = null;
      selectFolder(target);
      return;
    }
    if (target === path) {
      folderPrompt = null;
      return;
    }
    folderPrompt = null;
    folderBusy = true;
    try {
      const page = await api.notes({});
      const affected = page.notes.filter((n) => moveFolder(n.folder, path, target) !== n.folder);
      for (const summary of affected) {
        const note = await api.note(summary.id);
        if (note.content === null) {
          toast('含非文本正文，无法移动', 'fail');
          break;
        }
        await api.updateNote(note.id, {
          title: note.title,
          tags: note.tags,
          body: note.content,
          folder: moveFolder(note.folder, path, target),
          pinned: note.pinned,
          expectedRevision: note.rev,
        });
      }
      for (const folder of [...extraFolders]) {
        const moved = moveFolder(folder, path, target);
        if (moved !== folder) {
          extraFolders.delete(folder);
          if (moved) extraFolders.add(moved);
        }
      }
      extraFolders.add(target);
      if (folderFilter === path || folderFilter.startsWith(`${path}/`)) {
        folderFilter = moveFolder(folderFilter, path, target);
      }
      toast('已移动');
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '移动失败', 'fail');
      void refresh();
    } finally {
      folderBusy = false;
    }
  }

  // ---- 打开 / 新建 / 离开 ----

  function resetDraft(
    title: string,
    body: string,
    tags: string,
    folder: string,
    pinned: boolean,
  ): void {
    draftTitle = title;
    draftBody = body;
    draftTags = tags;
    draftFolder = folder;
    draftPinned = pinned;
    snapshot = { title, body, tags, folder, pinned };
    selStart = 0;
    selEnd = 0;
    preview = false;
    previewHtml = '';
    conflict = null;
  }

  async function openNote(id: string): Promise<void> {
    try {
      const note = await api.note(id);
      editingId = note.id;
      baseRev = note.rev;
      resetDraft(note.title, note.content ?? '', formatTags(note.tags), note.folder, note.pinned);
      editorOpen = true;
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '笔记读取失败', 'fail');
    }
  }

  function newNote(): void {
    editingId = null;
    baseRev = 0;
    resetDraft('', '', '', folderFilter, false);
    editorOpen = true;
  }

  function leaveEditor(): void {
    editorOpen = false;
    discardOpen = false;
    conflict = null;
    preview = false;
    closeHistory();
  }

  function backToList(): void {
    if (dirty) discardOpen = true;
    else leaveEditor();
  }

  // ---- 保存与冲突合并 ----

  async function save(): Promise<void> {
    if (saving || !dirty) return;
    saving = true;
    const input = {
      title: draftTitle.trim(),
      tags: parseTags(draftTags),
      folder: normalizeFolder(draftFolder),
      pinned: draftPinned,
      body: draftBody,
    };
    try {
      if (editingId === null) {
        const created = await api.createNote(input);
        editingId = created.id;
        baseRev = created.rev;
        toast('已新建');
      } else {
        const result = await api.updateNote(editingId, { ...input, expectedRevision: baseRev });
        baseRev = result.rev;
        toast('已保存');
      }
      snapshot = {
        title: draftTitle,
        body: draftBody,
        tags: draftTags,
        folder: draftFolder,
        pinned: draftPinned,
      };
      conflict = null;
    } catch (cause) {
      if (
        cause instanceof ApiError &&
        cause.status === 409 &&
        isConflictBody(cause.body) &&
        cause.body.current
      ) {
        conflict = cause.body.current;
      } else {
        toast(cause instanceof Error ? cause.message : '保存失败', 'fail');
      }
    } finally {
      saving = false;
    }
  }

  /** 以草稿覆盖服务端：基准 rev 换成冲突体里的当前 rev 再提交。 */
  function keepDraft(): void {
    if (!conflict) return;
    baseRev = conflict.rev;
    conflict = null;
    void save();
  }

  function loadServerVersion(): void {
    if (!conflict) return;
    baseRev = conflict.rev;
    resetDraft(
      conflict.title,
      conflict.content ?? '',
      formatTags(conflict.tags),
      conflict.folder,
      conflict.pinned,
    );
    toast('已载入服务端版本');
  }

  // ---- 删除 / 恢复 / 彻底删除 / 置顶 ----

  async function doDelete(): Promise<void> {
    if (!deleteTarget) return;
    const id = deleteTarget.id;
    deleting = true;
    try {
      await api.deleteNote(id);
      toast('已移入回收站');
      deleteTarget = null;
      if (editorOpen && editingId === id) leaveEditor();
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '删除失败', 'fail');
    } finally {
      deleting = false;
    }
  }

  async function doHardDelete(): Promise<void> {
    if (!hardTarget) return;
    const id = hardTarget.id;
    hardDeleting = true;
    try {
      await api.hardDeleteNote(id);
      toast('已彻底删除');
      hardTarget = null;
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '删除失败', 'fail');
    } finally {
      hardDeleting = false;
    }
  }

  async function restoreNote(note: NoteSummary): Promise<void> {
    restoring = note.id;
    try {
      await api.restoreNote(note.id);
      toast('已恢复');
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '恢复失败', 'fail');
    } finally {
      restoring = null;
    }
  }

  /** 列表行置顶开关：读全文后正常 PUT（CAS），pinned 取反。 */
  async function togglePin(note: NoteSummary): Promise<void> {
    pinning = note.id;
    try {
      const full = await api.note(note.id);
      if (full.content === null) {
        toast('非文本正文，无法置顶', 'fail');
        return;
      }
      await api.updateNote(full.id, {
        title: full.title,
        tags: full.tags,
        body: full.content,
        folder: full.folder,
        pinned: !full.pinned,
        expectedRevision: full.rev,
      });
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '置顶失败', 'fail');
    } finally {
      pinning = null;
    }
  }

  // ---- 版本历史 ----

  async function openHistory(): Promise<void> {
    if (editingId === null) return;
    historyOpen = true;
    selectedVersion = null;
    historyLoading = true;
    try {
      versions = (await api.noteVersions(editingId)).versions;
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '版本读取失败', 'fail');
      historyOpen = false;
    } finally {
      historyLoading = false;
    }
  }

  function closeHistory(): void {
    historyOpen = false;
    selectedVersion = null;
  }

  async function selectVersion(rev: number): Promise<void> {
    if (editingId === null) return;
    versionLoading = true;
    try {
      selectedVersion = await api.noteVersion(editingId, rev);
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '版本读取失败', 'fail');
    } finally {
      versionLoading = false;
    }
  }

  /** 恢复=该版内容作为新一次 put（rev+1）；409 走既有合并 UI。 */
  async function doRestoreVersion(): Promise<void> {
    if (editingId === null || !selectedVersion || restoringVersion) return;
    restoringVersion = true;
    try {
      await api.restoreVersion(editingId, selectedVersion.rev, baseRev);
      const note = await api.note(editingId);
      baseRev = note.rev;
      resetDraft(note.title, note.content ?? '', formatTags(note.tags), note.folder, note.pinned);
      toast('已恢复');
      closeHistory();
    } catch (cause) {
      if (
        cause instanceof ApiError &&
        cause.status === 409 &&
        isConflictBody(cause.body) &&
        cause.body.current
      ) {
        conflict = cause.body.current;
        closeHistory();
      } else {
        toast(cause instanceof Error ? cause.message : '恢复失败', 'fail');
      }
    } finally {
      restoringVersion = false;
    }
  }

  // ---- 工具栏 ----

  async function applyEdit(result: EditResult): Promise<void> {
    draftBody = result.text;
    selStart = result.selStart;
    selEnd = result.selEnd;
    await tick();
    textarea?.focus();
    textarea?.setSelectionRange(result.selStart, result.selEnd);
  }

  function trackSelection(): void {
    if (!textarea) return;
    selStart = textarea.selectionStart;
    selEnd = textarea.selectionEnd;
  }

  function insertLink(): void {
    const r = wrapSelection(draftBody, selStart, selEnd, '[', '](url)', '链接文字');
    // 选中 url 占位，便于直接覆盖粘贴。
    void applyEdit({ ...r, selStart: r.selEnd + 2, selEnd: r.selEnd + 5 });
  }

  async function uploadImage(file: File): Promise<void> {
    uploading = true;
    try {
      const blob = await api.uploadBlob(file);
      // 存储口径统一 qx-blob:<sha256>（契约5），预览时再解析为 URL。
      await applyEdit(insertText(draftBody, selStart, `![图片](${blobRef(blob.sha256)})`));
      toast('图片已插入');
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '图片上传失败', 'fail');
    } finally {
      uploading = false;
      if (fileInput) fileInput.value = '';
    }
  }

  function onEditorKeydown(e: KeyboardEvent): void {
    if ((e.ctrlKey || e.metaKey) && e.key === 's') {
      e.preventDefault();
      void save();
    }
  }

  /** 编辑器里的删除：用当前草稿信息组一条列表行给确认弹层。 */
  function deleteFromEditor(): void {
    if (editingId === null) return;
    deleteTarget = {
      id: editingId,
      rev: baseRev,
      deleted: false,
      title: draftTitle,
      tags: parseTags(draftTags),
      folder: draftFolder,
      pinned: draftPinned,
      mtimeMs: 0,
      size: 0,
      updatedAt: 0,
    };
  }
</script>

{#snippet folderRows(nodes: FolderNode[], depth: number)}
  {#each nodes as node (node.path)}
    <div
      class="group flex items-center gap-0.5 rounded-md py-0.5 pr-1 hover:bg-surface2/60"
      style="padding-left:{depth * 12}px"
    >
      {#if node.children.length > 0}
        <button
          class="focus-ring w-4 shrink-0 text-[10px] text-muted"
          aria-label="{collapsed.has(node.path) ? '展开' : '折叠'} {node.name}"
          aria-expanded={!collapsed.has(node.path)}
          onclick={() => toggleCollapse(node.path)}
          >{collapsed.has(node.path) ? '▸' : '▾'}</button
        >
      {:else}
        <span class="w-4 shrink-0"></span>
      {/if}
      <button
        class="focus-ring min-w-0 flex-1 truncate rounded-md px-1.5 py-1 text-left text-[13px] {folderFilter ===
        node.path
          ? 'bg-surface2 font-semibold'
          : ''}"
        aria-pressed={folderFilter === node.path}
        onclick={() => selectFolder(node.path)}>{node.name}</button
      >
      <button
        class="focus-ring hidden shrink-0 rounded px-1 text-[11px] text-muted hover:text-fg group-hover:block"
        title="重命名"
        aria-label="重命名 {node.path}"
        onclick={() => openRenameFolder(node.path)}>✎</button
      >
      <button
        class="focus-ring hidden shrink-0 rounded px-1 text-[11px] text-muted hover:text-fg group-hover:block"
        title="新建子文件夹"
        aria-label="在 {node.path} 下新建文件夹"
        onclick={() => openCreateFolder(node.path)}>＋</button
      >
    </div>
    {#if !collapsed.has(node.path)}
      {@render folderRows(node.children, depth + 1)}
    {/if}
  {/each}
{/snippet}

{#if !editorOpen}
  <!-- ================= 列表 ================= -->
  <div class="pagehead">
    <div class="flex items-center gap-3">
      <h1>笔记</h1>
      <span class="live-pill">
        <span class="dot {failure ? 'dot-warn' : 'dot-on'}"></span>
        {#if failure}连接中断{:else}live · {liveSeconds}s{/if}
      </span>
    </div>
    <div class="flex items-center gap-2.5">
      <button class="btn btn-ghost btn-sm focus-ring" aria-pressed={trash} onclick={toggleTrash}
        >{trash ? '返回笔记' : '回收站'}</button
      >
      <button class="btn btn-primary btn-sm focus-ring" onclick={newNote}>＋ 新建笔记</button>
    </div>
  </div>

  <div class={trash ? '' : 'grid gap-4 lg:grid-cols-[220px_1fr]'}>
    {#if !trash}
      <aside class="card hidden self-start p-3 lg:block" aria-label="文件夹">
        <div class="mb-1.5 flex items-center justify-between px-1">
          <span class="text-xs font-medium text-muted">文件夹</span>
          <button
            class="focus-ring rounded px-1 text-[13px] text-muted hover:text-fg"
            title="新建文件夹"
            aria-label="新建文件夹"
            onclick={() => openCreateFolder('')}>＋</button
          >
        </div>
        <button
          class="focus-ring mb-0.5 w-full truncate rounded-md px-1.5 py-1 text-left text-[13px] {folderFilter ===
          ''
            ? 'bg-surface2 font-semibold'
            : ''}"
          aria-pressed={folderFilter === ''}
          onclick={() => selectFolder('')}>全部笔记</button
        >
        {@render folderRows(folderNodes, 0)}
      </aside>
    {/if}

    <div class="min-w-0">
      <div class="mb-3.5 flex flex-wrap items-center gap-2.5">
        <input
          class="focus-ring min-w-[220px] flex-1 rounded-lg border border-line bg-surface2 px-3 py-2 text-[13px] placeholder:text-muted/70"
          type="search"
          placeholder="搜索标题与正文"
          aria-label="搜索笔记"
          value={q}
          oninput={(e) => onSearchInput(e.currentTarget.value)}
        />
        <select
          class="focus-ring rounded-lg border border-line bg-surface2 px-3 py-2 text-[13px]"
          aria-label="按标签过滤"
          bind:value={tagFilter}
          onchange={() => void refresh()}
        >
          <option value="">全部标签</option>
          {#each tagOptions as tag (tag)}
            <option value={tag}>{tag}</option>
          {/each}
        </select>
      </div>

      {#if failure}
        <div
          class="mb-4 rounded-lg border border-warn/45 bg-warn/10 px-3 py-2.5 text-[13px] text-warn"
          role="alert"
        >
          连接中断，正在重试——下方数据可能已过期。
        </div>
      {/if}

      {#if !loaded}
        <div class="card p-8 text-center text-sm text-muted">加载中…</div>
      {:else if failure && notes.length === 0}
        <div class="card px-6 py-14 text-center">
          <div class="text-[15px] font-semibold">笔记列表读取失败</div>
          <button class="btn btn-primary focus-ring mt-5" onclick={() => void refresh()}>重试</button>
        </div>
      {:else if notes.length === 0}
        <div class="card px-6 py-14 text-center">
          {#if filtering}
            <div class="text-[15px] font-semibold">没有匹配的笔记</div>
            <button class="btn btn-primary focus-ring mt-5" onclick={clearFilters}>清除筛选</button>
          {:else if trash}
            <div class="text-[15px] font-semibold">回收站是空的</div>
            <button class="btn btn-primary focus-ring mt-5" onclick={toggleTrash}>返回笔记列表</button>
          {:else if folderFilter}
            <div class="text-[15px] font-semibold">该文件夹暂无笔记</div>
            <button class="btn btn-primary focus-ring mt-5" onclick={newNote}>新建笔记</button>
          {:else}
            <div class="text-[15px] font-semibold">还没有笔记</div>
            <button class="btn btn-primary focus-ring mt-5" onclick={newNote}>新建笔记</button>
          {/if}
        </div>
      {:else}
        <div class="card overflow-hidden">
          {#each notes as note (note.id)}
            {#if trash}
              <div class="gov-row">
                <div class="min-w-0 flex-1">
                  <div class="truncate text-[13.5px] font-medium">{displayTitle(note.title)}</div>
                  <div class="cell-sub flex items-center gap-2">
                    <span>{relativeTime(note.updatedAt)}</span>
                    {#if note.folder}<span class="truncate">{note.folder}</span>{/if}
                    {#each note.tags as tag (tag)}<span class="tag">{tag}</span>{/each}
                  </div>
                </div>
                <button
                  class="btn btn-ghost btn-sm focus-ring shrink-0"
                  disabled={restoring === note.id}
                  onclick={() => void restoreNote(note)}
                  >{restoring === note.id ? '恢复中…' : '恢复'}</button
                >
                <button
                  class="btn btn-danger btn-sm focus-ring shrink-0"
                  onclick={() => (hardTarget = note)}>彻底删除</button
                >
              </div>
            {:else}
              <div
                class="gov-row cursor-pointer hover:bg-surface2/50"
                role="button"
                tabindex="0"
                onclick={() => void openNote(note.id)}
                onkeydown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    void openNote(note.id);
                  }
                }}
              >
                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-1.5 truncate text-[13.5px] font-medium">
                    {#if note.pinned}<span title="已置顶" aria-label="已置顶">📌</span>{/if}
                    <span class="truncate">{displayTitle(note.title)}</span>
                  </div>
                  <div class="cell-sub flex items-center gap-2">
                    <span>{relativeTime(note.updatedAt)}</span>
                    {#if note.folder}<span class="truncate">{note.folder}</span>{/if}
                    {#each note.tags as tag (tag)}<span class="tag">{tag}</span>{/each}
                  </div>
                </div>
                <button
                  class="btn btn-ghost btn-sm focus-ring shrink-0"
                  aria-pressed={note.pinned}
                  disabled={pinning === note.id}
                  onclick={(e) => {
                    e.stopPropagation();
                    void togglePin(note);
                  }}>{note.pinned ? '取消置顶' : '置顶'}</button
                >
                <button
                  class="btn btn-ghost btn-sm focus-ring shrink-0"
                  aria-label="删除 {displayTitle(note.title)}"
                  onclick={(e) => {
                    e.stopPropagation();
                    deleteTarget = note;
                  }}>删除</button
                >
              </div>
            {/if}
          {/each}
        </div>
      {/if}
    </div>
  </div>
{:else}
  <!-- ================= 编辑器 ================= -->
  <div class="pagehead">
    <div class="flex items-center gap-3">
      <button class="btn btn-ghost btn-sm focus-ring" onclick={backToList}>← 列表</button>
      <h1>{editingId === null ? '新建笔记' : '编辑笔记'}</h1>
      {#if saving}<span class="live-pill">保存中…</span>{/if}
    </div>
    <div class="flex items-center gap-2.5">
      {#if editingId !== null}
        <button class="btn btn-ghost btn-sm focus-ring" onclick={() => void openHistory()}
          >历史</button
        >
      {/if}
      <button
        class="btn btn-ghost btn-sm focus-ring"
        aria-pressed={preview}
        onclick={() => (preview = !preview)}>{preview ? '关闭预览' : '预览'}</button
      >
      {#if editingId !== null}
        <button class="btn btn-danger btn-sm focus-ring" onclick={deleteFromEditor}>删除</button>
      {/if}
      <button
        class="btn btn-primary btn-sm focus-ring"
        disabled={!dirty || saving || conflict !== null}
        onclick={() => void save()}>保存</button
      >
    </div>
  </div>

  {#if conflict}
    <div class="card mb-4 border-warn/45 p-4" role="alert">
      <div class="text-[14px] font-semibold">版本冲突</div>
      <p class="mt-1 text-[13px] text-muted">
        这篇笔记已被其他端修改（rev {conflict.rev}）。对照后选择保留哪边。
      </p>
      <div class="mt-3 grid gap-3 lg:grid-cols-2">
        <div class="rounded-lg border border-line bg-surface2 p-3">
          <div class="mb-2 text-xs font-medium text-muted">你的草稿</div>
          <div class="text-[13px] font-semibold">{displayTitle(draftTitle)}</div>
          <pre
            class="mt-1 max-h-56 overflow-y-auto whitespace-pre-wrap font-mono text-[12px] leading-[1.7]">{draftBody}</pre>
        </div>
        <div class="rounded-lg border border-line bg-surface2 p-3">
          <div class="mb-2 text-xs font-medium text-muted">
            服务端 · {relativeTime(conflict.updatedAt)}
          </div>
          <div class="text-[13px] font-semibold">{displayTitle(conflict.title)}</div>
          <pre
            class="mt-1 max-h-56 overflow-y-auto whitespace-pre-wrap font-mono text-[12px] leading-[1.7]">{conflict.content ??
              ''}</pre>
        </div>
      </div>
      <div class="mt-3 flex justify-end gap-2.5">
        <button class="btn btn-ghost btn-sm focus-ring" onclick={loadServerVersion}
          >载入服务端版本</button
        >
        <button class="btn btn-primary btn-sm focus-ring" disabled={saving} onclick={keepDraft}
          >用草稿覆盖</button
        >
      </div>
    </div>
  {/if}

  <input
    class="focus-ring mb-2.5 w-full rounded-lg border border-line bg-surface2 px-3 py-2 text-[15px] font-semibold placeholder:text-muted/70"
    placeholder="标题"
    aria-label="笔记标题"
    bind:value={draftTitle}
  />

  <div class="mb-2.5 flex flex-wrap items-center gap-1.5">
    <button
      class="btn btn-ghost btn-sm focus-ring"
      title="加粗"
      onclick={() => void applyEdit(wrapSelection(draftBody, selStart, selEnd, '**', '**', '粗体'))}
      >加粗</button
    >
    <button
      class="btn btn-ghost btn-sm focus-ring"
      title="斜体"
      onclick={() => void applyEdit(wrapSelection(draftBody, selStart, selEnd, '*', '*', '斜体'))}
      >斜体</button
    >
    <button
      class="btn btn-ghost btn-sm focus-ring"
      title="标题"
      onclick={() => void applyEdit(prefixLines(draftBody, selStart, selEnd, '## '))}>标题</button
    >
    <button
      class="btn btn-ghost btn-sm focus-ring"
      title="列表"
      onclick={() => void applyEdit(prefixLines(draftBody, selStart, selEnd, '- '))}>列表</button
    >
    <button class="btn btn-ghost btn-sm focus-ring" title="链接" onclick={insertLink}>链接</button>
    <button
      class="btn btn-ghost btn-sm focus-ring"
      title="上传图片"
      disabled={uploading}
      onclick={() => fileInput?.click()}>{uploading ? '上传中…' : '图片'}</button
    >
    <input
      bind:this={fileInput}
      type="file"
      accept="image/png,image/jpeg,image/gif,image/webp"
      class="hidden"
      aria-hidden="true"
      tabindex="-1"
      onchange={(e) => {
        const file = e.currentTarget.files?.[0];
        if (file) void uploadImage(file);
      }}
    />
  </div>

  <div class={preview ? 'grid gap-3 lg:grid-cols-2' : ''}>
    <textarea
      bind:this={textarea}
      bind:value={draftBody}
      class="focus-ring h-[420px] w-full resize-y rounded-xl border border-line bg-surface2 p-3.5 font-mono text-[13px] leading-[1.8] placeholder:text-muted/70"
      placeholder="正文（Markdown）"
      aria-label="笔记正文"
      spellcheck="false"
      onselect={trackSelection}
      onclick={trackSelection}
      onkeyup={trackSelection}
      onkeydown={onEditorKeydown}
    ></textarea>
    {#if preview}
      <div class="md-preview card h-[420px] overflow-y-auto p-3.5">
        <!-- eslint-disable-next-line svelte/no-at-html-tags -- markdown.ts 已转义原始 HTML 并中和危险链接 -->
        {@html previewHtml}
      </div>
    {/if}
  </div>

  <div class="mt-2.5 flex flex-wrap items-center gap-2.5">
    <label class="text-[13px] text-muted" for="note-tags">标签</label>
    <input
      id="note-tags"
      class="focus-ring min-w-[160px] flex-1 rounded-lg border border-line bg-surface2 px-3 py-2 text-[13px] placeholder:text-muted/70"
      placeholder="逗号分隔"
      bind:value={draftTags}
    />
    <label class="text-[13px] text-muted" for="note-folder">文件夹</label>
    <input
      id="note-folder"
      class="focus-ring min-w-[160px] flex-1 rounded-lg border border-line bg-surface2 px-3 py-2 text-[13px] placeholder:text-muted/70"
      placeholder="如 工作/项目"
      bind:value={draftFolder}
    />
    <label class="flex items-center gap-1.5 text-[13px] text-muted">
      <input type="checkbox" class="focus-ring" bind:checked={draftPinned} />
      置顶
    </label>
  </div>
{/if}

{#if historyOpen}
  <!-- ================= 版本历史抽屉 ================= -->
  <div
    class="fixed inset-0 z-40 bg-[rgba(7,10,16,.4)]"
    role="presentation"
    onclick={closeHistory}
  ></div>
  <div
    class="fixed inset-y-0 right-0 z-50 flex w-[min(94vw,600px)] flex-col border-l border-line-strong bg-surface shadow-[0_8px_24px_rgba(0,0,0,.45)]"
    role="dialog"
    aria-modal="true"
    aria-label="版本历史"
    tabindex="-1"
    onkeydown={(e) => {
      if (e.key === 'Escape') closeHistory();
    }}
  >
    <header class="flex items-center justify-between border-b border-line px-5 py-4">
      <h2 class="text-[15px] font-semibold">版本历史</h2>
      <button class="btn btn-ghost btn-sm focus-ring" onclick={closeHistory}>关闭</button>
    </header>
    <div class="flex-1 overflow-y-auto p-4">
      {#if historyLoading}
        <div class="py-8 text-center text-sm text-muted">加载中…</div>
      {:else if versions.length === 0}
        <div class="py-8 text-center text-sm text-muted">暂无历史版本</div>
      {:else}
        <div class="card overflow-hidden">
          {#each versions as ver (ver.rev)}
            <button
              class="gov-row w-full text-left {selectedVersion?.rev === ver.rev
                ? 'bg-surface2/70'
                : 'hover:bg-surface2/50'}"
              aria-pressed={selectedVersion?.rev === ver.rev}
              onclick={() => void selectVersion(ver.rev)}
            >
              <div class="min-w-0 flex-1">
                <div class="truncate text-[13px] font-medium">
                  rev {ver.rev} · {displayTitle(ver.title)}
                </div>
                <div class="cell-sub flex items-center gap-2">
                  <span>{relativeTime(ver.createdAt)}</span>
                  {#if ver.folder}<span class="truncate">{ver.folder}</span>{/if}
                </div>
              </div>
            </button>
          {/each}
        </div>
      {/if}

      {#if versionLoading}
        <div class="py-6 text-center text-sm text-muted">加载中…</div>
      {:else if selectedVersion}
        <div class="mt-4 grid gap-3 lg:grid-cols-2">
          <div class="rounded-lg border border-line bg-surface2 p-3">
            <div class="mb-2 text-xs font-medium text-muted">
              rev {selectedVersion.rev} · {relativeTime(selectedVersion.createdAt)}
            </div>
            <div class="text-[13px] font-semibold">{displayTitle(selectedVersion.title)}</div>
            <pre
              class="mt-1 max-h-64 overflow-y-auto whitespace-pre-wrap font-mono text-[12px] leading-[1.7]">{selectedVersion.content ??
                '正文不可用'}</pre>
          </div>
          <div class="rounded-lg border border-line bg-surface2 p-3">
            <div class="mb-2 text-xs font-medium text-muted">当前草稿</div>
            <div class="text-[13px] font-semibold">{displayTitle(draftTitle)}</div>
            <pre
              class="mt-1 max-h-64 overflow-y-auto whitespace-pre-wrap font-mono text-[12px] leading-[1.7]">{draftBody}</pre>
          </div>
        </div>
        <div class="mt-3 flex justify-end">
          <button
            class="btn btn-primary btn-sm focus-ring"
            disabled={restoringVersion}
            onclick={() => void doRestoreVersion()}
            >{restoringVersion ? '恢复中…' : '恢复此版'}</button
          >
        </div>
      {/if}
    </div>
  </div>
{/if}

<ConfirmDialog
  open={deleteTarget !== null}
  title="删除笔记"
  body={deleteTarget ? `「${displayTitle(deleteTarget.title)}」将移入回收站，可恢复。` : ''}
  confirmLabel="删除"
  busy={deleting}
  onConfirm={() => void doDelete()}
  onClose={() => {
    if (!deleting) deleteTarget = null;
  }}
/>

<ConfirmDialog
  open={hardTarget !== null}
  title="彻底删除"
  body={hardTarget ? `「${displayTitle(hardTarget.title)}」将被永久删除，不可恢复。` : ''}
  confirmLabel="彻底删除"
  busy={hardDeleting}
  onConfirm={() => void doHardDelete()}
  onClose={() => {
    if (!hardDeleting) hardTarget = null;
  }}
/>

<ConfirmDialog
  open={discardOpen}
  title="放弃修改"
  body="未保存的内容将丢失。"
  confirmLabel="放弃"
  onConfirm={leaveEditor}
  onClose={() => (discardOpen = false)}
/>

<PromptDialog
  open={folderPrompt !== null}
  title={folderPrompt?.mode === 'rename' ? '重命名文件夹' : '新建文件夹'}
  value={folderPrompt?.value ?? ''}
  placeholder="如 工作/项目"
  confirmLabel={folderPrompt?.mode === 'rename' ? '移动' : '创建'}
  busy={folderBusy}
  onConfirm={(value) => void submitFolder(value)}
  onClose={() => {
    if (!folderBusy) folderPrompt = null;
  }}
/>