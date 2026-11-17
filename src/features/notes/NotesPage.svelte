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
    RemoteSyncStatus,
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
  import FolderTree from '../../lib/notes/FolderTree.svelte';
  import VersionDrawer from '../../lib/notes/VersionDrawer.svelte';
  import OrganizePanel from '../../lib/notes/OrganizePanel.svelte';
  import SyncStatusBadge from '../../components/SyncStatusBadge.svelte';
  import { isConflict, parseConflict, conflictBadge } from '../../lib/notes/conflict';
  import {
    buildFolderTree,
    deleteFolderMap,
    filterByFolder,
    normalizeFolder,
    renameFolderMap,
    sortNotesPinned,
  } from '../../lib/notes/tree';
  import { blobRef, blobSha, imageMimeFromBytes, isBlobRef } from '../../lib/notes/blob';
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
  let editFolder = $state('');
  let editPinned = $state(false);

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

  // ---- B4：文件夹树 / 置顶 / 同步状态 / 版本历史 / 列表右键菜单 ----
  let folderFilter = $state('');
  // 空文件夹无笔记承载：仅会话级显示；持久化靠笔记 folder 字段（契约⑤）。
  let extraFolders = $state<string[]>([]);
  let syncStatus = $state<RemoteSyncStatus | null>(null);
  let versionsOpen = $state(false);
  let noteMenu = $state<{ x: number; y: number; note: NoteMeta } | null>(null);
  let removeTarget = $state<NoteMeta | null>(null);
  let folderDialog = $state<{
    mode: 'create' | 'rename' | 'move';
    parent: string;
    path: string;
    initial: string;
  } | null>(null);
  let deleteFolderPath = $state<string | null>(null);

  const folderTree = $derived(buildFolderTree(notes, extraFolders));
  const visibleNotes = $derived(sortNotesPinned(filterByFolder(notes, folderFilter)));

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

  // ---- AI 整理（B4 契约⑥：内嵌侧面板；进度/取消在面板，撤销快照由页面持有） ----
  let organizing = $state(false);
  let organizeOpen = $state(false);
  let organizeUndo = $state<{ path: string; body: string } | null>(null);
  let pendingOrganizeResult = $state('');
  const dshProxyBase = $derived(harness.status.phase === 'ready' ? (harness.proxyUrl ?? '') : '');
  const canUndoOrganize = $derived(organizeUndo !== null && organizeUndo.path === activePath);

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

  // 同步状态徽标：库就绪读一次 + 轻量轮询（引擎 30s 一轮）。
  $effect(() => {
    if (!vault) return;
    void refreshSyncStatus();
    const timer = setInterval(() => void refreshSyncStatus(), 15_000);
    return () => clearInterval(timer);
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

  // 预览图解析：qx-blob 引用走 notes_fetch_blob、相对路径 assets/ 走 notes_read_asset
  // → data: URL（CSP 允许）。assetProtocol scope 不含 vault，故不用 convertFileSrc。
  // 版本号防切篇竞态。正文引用形式保持不变（契约②）。
  $effect(() => {
    const html = previewHtml;
    const v = vault;
    const version = ++previewVersion;
    if (!html) {
      resolvedHtml = '';
      return;
    }
    const doc = new DOMParser().parseFromString(html, 'text/html');
    const imgs = Array.from(doc.querySelectorAll('img[src]')).filter((img) => {
      const src = img.getAttribute('src') ?? '';
      return isBlobRef(src) || isRelativeAsset(src);
    });
    if (imgs.length === 0) {
      resolvedHtml = html;
      return;
    }
    void (async () => {
      for (const img of imgs) {
        const src = img.getAttribute('src') ?? '';
        try {
          const sha = blobSha(src);
          const bytes =
            sha !== null
              ? await call<number[]>('notes_fetch_blob', { vault: v, sha })
              : await call<number[]>('notes_read_asset', { vault: v, path: src });
          if (version !== previewVersion) return;
          const data = Uint8Array.from(bytes);
          const mime = sha !== null ? imageMimeFromBytes(data) : imageMime(src);
          img.setAttribute('src', `data:${mime};base64,${bytesToBase64(data)}`);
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
      editFolder = content.meta.folder;
      editPinned = content.meta.pinned;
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
        folder: editFolder,
        pinned: editPinned,
        body: activeNote.body,
        expectedUpdated: activeNote.meta.updated,
      });
      if (result.outcome === 'conflict') {
        // 用户编辑已在冲突副本里，绝不丢数据；编辑器载入磁盘现内容，并给出合并入口。
        activeNote = result.current;
        activePath = result.current.meta.path;
        editTitle = result.current.meta.title;
        editTags = result.current.meta.tags.join(', ');
        editFolder = result.current.meta.folder;
        editPinned = result.current.meta.pinned;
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
      editFolder = meta.folder;
      editPinned = meta.pinned;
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
      const meta = await call<NoteMeta>('notes_create', {
        vault,
        title,
        folder: folderFilter || null,
      });
      await refresh();
      await open(meta, true);
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  async function removeNote(path: string): Promise<void> {
    errorText = '';
    try {
      await call('notes_delete', { vault, path });
      if (activePath === path) {
        activeNote = null;
        activePath = null;
        dirty = false;
      }
      await refresh();
      toast.show('已移入回收站', undefined, 4000, 'info');
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
  }

  // ---- 图片上传（工具栏按钮 / 粘贴 / 拖拽共用；B4 契约②：blob 通道，正文插 qx-blob 引用） ----
  async function uploadImage(file: File): Promise<string> {
    try {
      const buf = await file.arrayBuffer();
      const bytes = Array.from(new Uint8Array(buf));
      const sha = await call<string>('notes_upload_blob', { vault, name: file.name, bytes });
      return blobRef(sha);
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
        const ref = await uploadImage(file);
        editor?.insertImage(ref, file.name.replace(/\.[^.]+$/, ''));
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
      folder: '',
      pinned: false,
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

  // ---- B4：同步状态 / 文件夹树 / 置顶 / AI 侧面板 / 版本恢复 ----
  async function refreshSyncStatus(): Promise<void> {
    try {
      syncStatus = await call<RemoteSyncStatus>('sync_remote_status');
    } catch {
      syncStatus = null;
    }
  }

  async function syncNow(): Promise<void> {
    try {
      await call('sync_remote_now');
      await refresh();
    } catch (error) {
      toast.show(error instanceof Error ? error.message : '同步失败', undefined, 5000, 'error');
    }
    await refreshSyncStatus();
  }

  function parentOf(folder: string): string {
    const i = folder.lastIndexOf('/');
    return i < 0 ? '' : folder.slice(0, i);
  }

  function createFolder(parent: string, name: string): void {
    const norm = normalizeFolder(name);
    if (!norm) {
      toast.show('文件夹名不能为空', undefined, 3000, 'warning');
      return;
    }
    const full = parent ? `${parent}/${norm}` : norm;
    if (!extraFolders.includes(full)) extraFolders = [...extraFolders, full];
    folderFilter = full;
  }

  /** 逐条落盘 folder 变更（契约⑤：改 folder 后正常 save+sync）。 */
  async function applyFolderMap(map: { path: string; folder: string }[]): Promise<number> {
    let failed = 0;
    for (const item of map) {
      try {
        if (activePath === item.path && dirty) await save();
        const content = await call<NoteContent>('notes_read', { vault, path: item.path });
        const result = await call<NoteSaveResult>('notes_save', {
          vault,
          path: item.path,
          title: content.meta.title,
          tags: content.meta.tags,
          body: content.body,
          folder: item.folder,
          pinned: content.meta.pinned,
          expectedUpdated: content.meta.updated,
        });
        if (result.outcome === 'conflict') {
          failed += 1;
          continue;
        }
        if (activePath === item.path) editFolder = item.folder;
      } catch {
        failed += 1;
      }
    }
    await refresh();
    if (failed > 0) {
      toast.show(`${failed} 篇移动失败（冲突或读取错误）`, undefined, 5000, 'warning');
    }
    return failed;
  }

  async function renameFolder(path: string, newName: string): Promise<void> {
    const norm = normalizeFolder(newName);
    if (!norm) return;
    const parent = parentOf(path);
    const next = parent ? `${parent}/${norm}` : norm;
    if (next === path) return;
    const map = renameFolderMap(notes, path, next);
    const failed = await applyFolderMap(map);
    const remap = (f: string): string =>
      f === path ? next : f.startsWith(`${path}/`) ? next + f.slice(path.length) : f;
    extraFolders = extraFolders.map(remap);
    folderFilter = remap(folderFilter);
    if (failed === 0 && map.length > 0) {
      toast.show(`${map.length} 篇已移动`, undefined, 3000, 'info');
    }
  }

  async function deleteFolder(path: string): Promise<void> {
    const map = deleteFolderMap(notes, path);
    const failed = await applyFolderMap(map);
    extraFolders = extraFolders.filter((f) => f !== path && !f.startsWith(`${path}/`));
    if (folderFilter === path || folderFilter.startsWith(`${path}/`)) {
      folderFilter = parentOf(path);
    }
    if (failed === 0 && map.length > 0) {
      toast.show(`${map.length} 篇已移到父层`, undefined, 3000, 'info');
    }
  }

  async function moveNote(notePath: string, folder: string): Promise<void> {
    const failed = await applyFolderMap([{ path: notePath, folder }]);
    if (failed === 0) toast.show('已移动', undefined, 3000, 'info');
  }

  async function togglePin(note: NoteMeta): Promise<void> {
    const target = activePath === note.path ? !editPinned : !note.pinned;
    try {
      if (activePath === note.path && dirty) await save();
      const content = await call<NoteContent>('notes_read', { vault, path: note.path });
      const result = await call<NoteSaveResult>('notes_save', {
        vault,
        path: note.path,
        title: content.meta.title,
        tags: content.meta.tags,
        body: content.body,
        folder: content.meta.folder,
        pinned: target,
        expectedUpdated: content.meta.updated,
      });
      if (result.outcome === 'conflict') {
        toast.show('笔记已被其它端修改，请先处理冲突', undefined, 5000, 'warning');
        return;
      }
      if (activePath === note.path) editPinned = target;
      await refresh();
    } catch (error) {
      toast.show(error instanceof Error ? error.message : '置顶失败', undefined, 5000, 'error');
    }
  }

  function applyOrganize(result: string): void {
    if (!activeNote || !activePath) return;
    organizeUndo = { path: activePath, body: activeNote.body };
    activeNote = { ...activeNote, body: result };
    markDirty();
    toast.show('已应用，可撤销', undefined, 3000, 'info');
  }

  function undoOrganize(): void {
    if (!organizeUndo || !activeNote || activePath !== organizeUndo.path) return;
    activeNote = { ...activeNote, body: organizeUndo.body };
    organizeUndo = null;
    markDirty();
  }

  async function onVersionRestored(): Promise<void> {
    versionsOpen = false;
    try {
      await call('sync_remote_now');
    } catch {
      // 恢复已生成新 rev，同步失败不阻断；下轮服务循环会收敛。
    }
    await refreshSyncStatus();
    await refresh();
    const meta = notes.find((n) => n.path === activePath);
    if (meta) await open(meta);
  }

  async function saveOrganizeAsNote(title: string): Promise<void> {
    if (!pendingOrganizeResult.trim()) return;
    try {
      const meta = await call<NoteMeta>('notes_create', { vault, title, folder: null });
      const result = await call<NoteSaveResult>('notes_save', {
        vault,
        path: meta.path,
        title,
        tags: ['ai-整理'],
        body: pendingOrganizeResult,
        expectedUpdated: meta.updated,
      });
      if (result.outcome === 'conflict') {
        toast.show(`与磁盘内容冲突，已存副本「${result.backupPath}」`, undefined, 6000, 'warning');
        return;
      }
      await refresh();
      organizeOpen = false;
      pendingOrganizeResult = '';
    } catch (error) {
      toast.show(error instanceof Error ? error.message : '保存失败', undefined, 5000, 'error');
    }
  }
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.key === 'Escape') noteMenu = null;
    onKeydown(e);
  }}
  onclick={() => (noteMenu = null)}
/>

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
        <!-- B4 契约⑤：文件夹树（folder 字段聚合；新建/重命名/删除/拖拽移动） -->
        <div class="max-h-44 shrink-0 overflow-y-auto border-b border-line p-1.5">
          <div class="flex items-center justify-between px-1 pb-1 text-xs text-muted">
            <span>文件夹</span>
            <button
              class="qx-btn qx-btn-ghost rounded px-1 py-0 text-xs"
              title="新建文件夹"
              onclick={() =>
                (folderDialog = { mode: 'create', parent: folderFilter, path: '', initial: '' })}
            >
              ＋
            </button>
          </div>
          <FolderTree
            node={folderTree}
            selected={folderFilter}
            onselect={(path) => (folderFilter = path)}
            oncreate={(parent) =>
              (folderDialog = { mode: 'create', parent, path: '', initial: '' })}
            onrename={(path) =>
              (folderDialog = {
                mode: 'rename',
                parent: '',
                path,
                initial: path.slice(path.lastIndexOf('/') + 1),
              })}
            ondelete={(path) => (deleteFolderPath = path)}
            ondropNote={(notePath, folder) => void moveNote(notePath, folder)}
          />
        </div>
        <div class="flex items-center justify-between px-2 py-1 text-xs text-muted">
          <span
            >{searchHits !== null
              ? `${searchHits.length} 条结果`
              : `${visibleNotes.length} 篇`}</span
          >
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
            {#each visibleNotes as note (note.path)}
              <li>
                <button
                  class="w-full rounded-lg px-2.5 py-2 text-left transition-colors outline-none hover:bg-accent-soft/60 focus-visible:ring-2 focus-visible:ring-accent/50 {activePath ===
                  note.path
                    ? 'bg-accent-soft'
                    : ''}"
                  draggable="true"
                  ondragstart={(e) => {
                    e.dataTransfer?.setData('text/qx-note', note.path);
                    if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
                  }}
                  oncontextmenu={(e) => {
                    e.preventDefault();
                    noteMenu = { x: e.clientX, y: e.clientY, note };
                  }}
                  onclick={() => onListClick(note)}
                >
                  <p class="flex items-center gap-1.5 truncate text-sm {activePath === note.path ? 'font-medium' : ''}">
                    {#if note.pinned}
                      <span class="shrink-0 text-accent" title="已置顶" aria-label="已置顶">📌</span>
                    {/if}
                    <span class="truncate">{note.title}</span>
                    {#if isConflict(note.path)}
                      <span class="shrink-0 rounded bg-warning/15 px-1 text-[10px] text-warning">{conflictBadge(parseConflict(note.path)?.kind ?? 'local')}</span>
                    {/if}
                  </p>
                  <p class="mt-0.5 truncate text-xs text-muted">{note.excerpt}</p>
                  <p class="mt-1 flex items-center gap-2 text-xs text-muted">
                    <span class="tabular-nums">{formatRelative(note.updated)}</span>
                    {#if note.folder}
                      <span class="max-w-20 truncate rounded bg-surface px-1" title={note.folder}>{note.folder}</span>
                    {/if}
                    {#each note.tags.slice(0, 3) as tag (tag)}
                      <span class="rounded bg-accent-soft px-1 text-muted">{tag}</span>
                    {/each}
                  </p>
                </button>
              </li>
            {/each}
            {#if visibleNotes.length === 0}
              <li class="px-2.5 py-6 text-center text-xs text-muted">
                {folderFilter ? '该文件夹暂无笔记' : '还没有笔记'}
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
              class="rounded-md p-0.5"
              title="立即同步"
              onclick={() => void syncNow()}
            >
              <SyncStatusBadge status={syncStatus} />
            </button>
            <button
              class="qx-btn qx-btn-ghost rounded-md px-2 py-1 text-xs"
              disabled={!activeNote}
              onclick={() => {
                void refreshSyncStatus();
                versionsOpen = true;
              }}
            >
              历史
            </button>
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
              onclick={() => {
                removeTarget = activeNote?.meta ?? null;
                removeOpen = true;
              }}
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
            <input
              class="w-32 shrink-0 rounded-md border border-transparent bg-transparent px-1.5 py-1 text-xs outline-none focus:border-line"
              placeholder="文件夹"
              bind:value={editFolder}
              oninput={markDirty}
            />
            <button
              class="size-7 shrink-0 rounded-md text-sm {editPinned
                ? 'bg-accent-soft text-accent'
                : 'text-muted hover:bg-accent-soft/60'}"
              title={editPinned ? '取消置顶' : '置顶'}
              aria-pressed={editPinned}
              onclick={() => {
                editPinned = !editPinned;
                markDirty();
              }}
            >
              📌
            </button>
          </div>
        {/if}
        {#if activeNote}
          <EditorToolbar
            disabled={!activeNote}
            {organizing}
            onAction={(action) => editor?.command(action)}
            onImage={() => imageInput?.click()}
            onOrganize={() => (organizeOpen = !organizeOpen)}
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
      <!-- B4 契约⑥：AI 整理内嵌侧面板（流式进度由面板计时呈现；应用后可撤销） -->
      <OrganizePanel
        open={organizeOpen}
        proxyBase={dshProxyBase}
        activePath={activePath}
        canUndo={canUndoOrganize}
        onclose={() => (organizeOpen = false)}
        onapply={applyOrganize}
        onundo={undoOrganize}
        onsaveas={(result) => {
          pendingOrganizeResult = result;
          saveAsTitleOpen = true;
        }}
        onrunning={(running) => (organizing = running)}
      />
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
  message={removeTarget ? `删除「${removeTarget.title}」？（移入回收站可找回）` : ''}
  confirmLabel="删除"
  danger
  onconfirm={() => {
    removeOpen = false;
    const target = removeTarget;
    removeTarget = null;
    if (target) void removeNote(target.path);
  }}
  oncancel={() => {
    removeOpen = false;
    removeTarget = null;
  }}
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

<!-- B4 契约③：版本历史抽屉（列表 + 两版对照 + 恢复走 CAS） -->
<VersionDrawer
  open={versionsOpen}
  {vault}
  path={activePath}
  status={syncStatus}
  onclose={() => (versionsOpen = false)}
  onrestored={() => void onVersionRestored()}
/>

<PromptDialog
  open={folderDialog !== null}
  title={folderDialog?.mode === 'create'
    ? '新建文件夹'
    : folderDialog?.mode === 'rename'
      ? '重命名文件夹'
      : '移动到文件夹'}
  label={folderDialog?.mode === 'move' ? '文件夹路径' : '名称'}
  placeholder={folderDialog?.mode === 'move' ? '留空移到根' : '如：生活/旅行'}
  initialValue={folderDialog?.initial ?? ''}
  confirmLabel="确定"
  onconfirm={(value) => {
    const dialog = folderDialog;
    folderDialog = null;
    if (!dialog) return;
    if (dialog.mode === 'create') createFolder(dialog.parent, value);
    else if (dialog.mode === 'rename') void renameFolder(dialog.path, value);
    else void moveNote(dialog.path, normalizeFolder(value));
  }}
  oncancel={() => (folderDialog = null)}
/>

<ConfirmDialog
  open={deleteFolderPath !== null}
  title="删除文件夹"
  message={deleteFolderPath ? `删除文件夹「${deleteFolderPath}」？其中笔记将移到父层。` : ''}
  confirmLabel="删除"
  danger
  onconfirm={() => {
    const path = deleteFolderPath;
    deleteFolderPath = null;
    if (path) void deleteFolder(path);
  }}
  oncancel={() => (deleteFolderPath = null)}
/>

{#if noteMenu}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="fixed z-50 min-w-36 rounded-lg border border-line bg-surface py-1 shadow-lg"
    style="left: {noteMenu.x}px; top: {noteMenu.y}px"
    role="menu"
    tabindex="-1"
    onclick={(e) => e.stopPropagation()}
  >
    <button
      class="block w-full px-3 py-1.5 text-left text-xs hover:bg-accent-soft"
      role="menuitem"
      onclick={() => {
        const note = noteMenu?.note;
        noteMenu = null;
        if (note) void togglePin(note);
      }}
    >
      {noteMenu.note.pinned ? '取消置顶' : '置顶'}
    </button>
    <button
      class="block w-full px-3 py-1.5 text-left text-xs hover:bg-accent-soft"
      role="menuitem"
      onclick={() => {
        const note = noteMenu?.note;
        noteMenu = null;
        if (note) {
          folderDialog = { mode: 'move', parent: '', path: note.path, initial: note.folder };
        }
      }}
    >
      移动到文件夹
    </button>
    <button
      class="block w-full px-3 py-1.5 text-left text-xs text-danger hover:bg-danger/10"
      role="menuitem"
      onclick={() => {
        const note = noteMenu?.note;
        noteMenu = null;
        if (note) {
          removeTarget = note;
          removeOpen = true;
        }
      }}
    >
      删除
    </button>
  </div>
{/if}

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