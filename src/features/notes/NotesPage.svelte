<script lang="ts">
  /**
   * 笔记页（M5）：列表 | CodeMirror 编辑 | Markdown 预览。
   * 纯文件库（ADR-006）；保存走原子写；删除入 .trash 可救。
   * v0.2：编辑器容器常驻（预览切换不销毁）、frontmatter 由 Rust 拼装
   * （notes_save 收结构化 title/tags）、自动保存（1.5s 防抖+失焦+Ctrl+S）、
   * 对话框组件化（去 window.prompt/confirm）。
   */
  import { onMount, tick } from 'svelte';
  import { marked } from 'marked';
  import { call } from '../../lib/ipc';
  import type { BridgeStatus, NoteContent, NoteMeta, NoteSaveResult } from '../../lib/ipc/contract';
  import { settings } from '../../stores/settings.svelte';
  import { harness } from '../../stores/harness.svelte';
  import { theme } from '../../stores/theme.svelte';
  import ConfirmDialog from '../../components/ConfirmDialog.svelte';
  import PromptDialog from '../../components/PromptDialog.svelte';
  import NoteEditor from './NoteEditor.svelte';
  import { AUTOSAVE_DEBOUNCE_MS, autosaveDecision, needsUnloadPrompt } from './autosave';

  let notes = $state<NoteMeta[]>([]);
  let filter = $state('');
  let activePath = $state<string | null>(null);
  let activeNote = $state<NoteContent | null>(null);
  let dirty = $state(false);
  let saving = $state(false);
  let errorText = $state('');
  let previewing = $state(false);
  let editor: NoteEditor | null = $state(null);
  // 结构化元数据编辑（frontmatter 的 UI 形态，用户不手写 YAML）。
  let editTitle = $state('');
  let editTags = $state('');

  // ---- 对话框状态 ----
  let createOpen = $state(false);
  let removeOpen = $state(false);
  let discardOpen = $state(false);
  let saveAsTitleOpen = $state(false);

  // ---- 笔记桥（qx-bridge：agent 工具 + AI 整理的通道） ----
  // 桥的部署入口从原插件页迁到这里：它只服务于笔记，未就绪时在页顶给一条
  // 状态条；三处事实都就位即整条隐藏，不占版面。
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
  // 整理请求走回环代理：外壳页面直连 DSH origin 是跨站 fetch，0.1.2 起
  // 会被 Strict cookie 鉴权 401（cookie 由服务端持有，见 harness::proxy）。
  const dshProxyBase = $derived(harness.status.phase === 'ready' ? harness.proxyUrl : '');

  const vault = $derived(settings.current?.notes.vaultDir ?? '');
  const dark = $derived(theme.resolved === 'dark');
  const filtered = $derived.by(() => {
    const keyword = filter.trim().toLowerCase();
    if (!keyword) return notes;
    return notes.filter(
      (note) =>
        note.title.toLowerCase().includes(keyword) ||
        note.path.toLowerCase().includes(keyword) ||
        note.tags.some((tag) => tag.toLowerCase().includes(keyword)),
    );
  });
  const previewHtml = $derived(
    activeNote ? (marked.parse(activeNote.body, { async: false }) as string) : '',
  );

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
    // 卸载前 flush 未保存内容（分析 S8/P1 修复）：
    // 此前只 clearTimeout —— 防抖窗口内的编辑随组件销毁一起消失且无提示。
    // 组件销毁（Svelte keep-alive 之外的路径）里 IPC 仍可用，直接 save。
    // 关窗路径无法可靠 await，故另用 beforeunload 提示用户。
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

  /**
   * 排一次防抖保存。
   *
   * 关键修复（分析 S8/P1）：旧实现在防抖回调里 `if (dirty && !saving)`，
   * 保存进行中时回调**空转且无人重调度** —— 大笔记下防抖必然落在一次
   * 保存的飞行窗口内，于是这轮编辑永远不落盘，且无任何提示。
   * 现在：保存中则重排一个定时器，保存结束后若仍 dirty 会再触发一轮。
   */
  function scheduleSave(): void {
    if (saveTimer !== null) clearTimeout(saveTimer);
    saveTimer = setTimeout(() => {
      saveTimer = null;
      void tickAutosave();
    }, AUTOSAVE_DEBOUNCE_MS);
  }

  /**
   * 防抖到期后的真实执行点（docs/18 S8 + B3）。
   * 决策逻辑在 ./autosave（纯函数，有单测覆盖），这里只做副作用。
   */
  async function tickAutosave(): Promise<void> {
    const decision = autosaveDecision({
      dirty,
      saving,
      hasActive: activeNote !== null,
    });
    switch (decision.kind) {
      case 'save':
        await save();
        return;
      case 'retry':
        // 保存正在飞行：重排一轮，绝不静默丢弃这次编辑。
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
      previewing = false;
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
      // 乐观并发（R0）：带上打开/上次保存时的 mtime，其它程序（如 agent
      // note_write 直写）改过文件则拒绝覆盖并返回磁盘现内容。
      const result = await call<NoteSaveResult>('notes_save', {
        vault,
        path: activeNote.meta.path,
        title: editTitle.trim() || activeNote.meta.title,
        tags: parseTags(editTags),
        body: activeNote.body,
        expectedUpdated: activeNote.meta.updated,
      });
      if (result.outcome === 'conflict') {
        // 用户编辑已在冲突副本里，绝不丢数据；编辑器载入磁盘现内容。
        errorText = `笔记已被其它程序修改过，你的编辑已保存到副本「${result.backupPath}」。编辑器已载入当前内容，请核对后合并。`;
        activeNote = result.current;
        activePath = result.current.meta.path;
        editTitle = result.current.meta.title;
        editTags = result.current.meta.tags.join(', ');
        dirty = false;
        await refresh();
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
      previewing = false;
      await refresh();
    } catch (error) {
      errorText = error instanceof Error ? error.message : String(error);
    }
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
      organizeError = '先写整理指令（例如：把重复的条目合并成一篇清单）';
      return;
    }
    organizing = true;
    organizeError = '';
    organizeResult = '';
    try {
      const response = await fetch(`${dshProxyBase}/qx/notes/organize`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          instruction: organizeInstruction.trim(),
          // 未选 = 全库整理；结果由模型自行取舍。
          paths: null,
        }),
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
      // frontmatter 由 Rust 拼装：直接给结构化字段（带 mtime 契约统一走乐观并发）。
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
      <!-- 笔记桥状态条：只在未就绪时出现（agent 工具与 AI 整理都走它）。 -->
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
      <!-- 列表 -->
      <aside class="flex w-64 shrink-0 flex-col border-r border-line">
        <div class="flex items-center gap-2 border-b border-line p-2">
          <input
            class="qx-input min-w-0 flex-1 rounded-md py-1"
            type="text"
            placeholder="标题/标签过滤"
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
        <ul class="min-h-0 flex-1 overflow-y-auto p-1.5">
          {#each filtered as note (note.path)}
            <li>
              <button
                class="w-full rounded-lg px-2.5 py-2 text-left transition-colors outline-none hover:bg-accent-soft/60 focus-visible:ring-2 focus-visible:ring-accent/50 {activePath ===
                note.path
                  ? 'bg-accent-soft'
                  : ''}"
                onclick={() => void open(note)}
              >
                <p class="truncate text-sm {activePath === note.path ? 'font-medium' : ''}">
                  {note.title}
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
        </ul>
      </aside>

      <!-- 编辑 / 预览 -->
      <div class="flex min-w-0 flex-1 flex-col">
        <div class="flex items-center gap-1 border-b border-line bg-surface px-3 py-1.5 text-xs">
          <span class="min-w-0 truncate text-muted">{activeNote?.meta.path ?? '未选择笔记'}</span>
          {#if dirty}<span class="shrink-0 text-accent">未保存</span>{/if}
          <span class="ml-auto flex shrink-0 items-center gap-1">
            <button
              class="qx-btn qx-btn-ghost rounded-md px-2 py-1 text-xs"
              title={dshProxyBase ? 'AI 整理（经 qx-bridge）' : '需先启动 DSH 并部署笔记桥'}
              disabled={!dshProxyBase || organizing}
              onclick={() => {
                organizeOpen = !organizeOpen;
                organizeError = '';
              }}
            >
              {organizing ? '整理中…' : 'AI 整理'}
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
              onclick={() => (previewing = !previewing)}
            >
              {previewing ? '编辑' : '预览'}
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
          <!-- 结构化元数据：frontmatter 的 UI 形态（修改即标脏，随保存写回）。 -->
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
          <!-- 编辑器容器常驻 DOM（hidden 切换）：预览来回切不销毁 CodeMirror。 -->
          <div class="min-h-0 flex-1 overflow-hidden {previewing ? 'hidden' : ''}">
            <NoteEditor
              bind:this={editor}
              doc={activeNote.body}
              {dark}
              onDocChange={(next) => {
                if (activeNote && next !== activeNote.body) {
                  activeNote = { ...activeNote, body: next };
                  markDirty();
                }
              }}
            />
          </div>
          {#if previewing}
            <div class="prose-notes min-h-0 flex-1 overflow-y-auto p-6">
              <!-- 个人笔记库，内容全部自产（本人撰写/AI 整理回写），无第三方注入面：豁免 XSS lint -->
              <!-- eslint-disable-next-line svelte/no-at-html-tags -->
              {@html previewHtml}
            </div>
          {/if}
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
  message={activeNote
    ? `删除「${editTitle || activeNote.meta.title}」？（移入 .trash 可找回）`
    : ''}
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
    border-radius: 4px;
    padding: 0.1rem 0.3rem;
    font-family: 'Cascadia Mono', Consolas, monospace;
    font-size: 0.875em;
  }
  .prose-notes :global(pre) {
    background: rgba(127, 127, 127, 0.12);
    border-radius: 8px;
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
