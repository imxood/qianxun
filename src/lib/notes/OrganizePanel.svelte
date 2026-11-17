<script lang="ts">
  /**
   * AI 整理内嵌侧面板（B4 契约⑥）：复用笔记桥 /qx/notes/organize。
   * 桥为一次性聚合返回：进度 = 客户端阶段提示 + 计时 + 可取消；
   * 应用结果到当前篇后可撤销（页面持有快照）。⛔ 无 WYSIWYG。
   */
  import { onDestroy } from 'svelte';

  let {
    open,
    proxyBase,
    activePath,
    canUndo,
    onclose,
    onapply,
    onundo,
    onsaveas,
    onrunning,
  }: {
    open: boolean;
    proxyBase: string;
    activePath: string | null;
    canUndo: boolean;
    onclose: () => void;
    onapply: (result: string) => void;
    onundo: () => void;
    onsaveas: (result: string) => void;
    onrunning: (running: boolean) => void;
  } = $props();

  let instruction = $state('');
  let scope = $state<'note' | 'all'>('note');
  let phase = $state<'idle' | 'running' | 'done' | 'error'>('idle');
  let elapsed = $state(0);
  let result = $state('');
  let error = $state('');
  let abort: AbortController | null = null;
  let timer: ReturnType<typeof setInterval> | null = null;

  const running = $derived(phase === 'running');
  const stageHint = $derived(elapsed < 3 ? '连接模型…' : '模型生成中…');

  $effect(() => {
    onrunning(running);
  });

  // 收起面板即取消在途请求，避免孤儿响应。
  $effect(() => {
    if (!open && running) cancel();
  });

  onDestroy(() => {
    abort?.abort();
    if (timer !== null) clearInterval(timer);
  });

  function cancel(): void {
    abort?.abort();
  }

  async function run(): Promise<void> {
    if (!instruction.trim()) {
      error = '先写整理指令';
      return;
    }
    phase = 'running';
    elapsed = 0;
    error = '';
    result = '';
    abort = new AbortController();
    timer = setInterval(() => (elapsed += 1), 1000);
    try {
      const response = await fetch(`${proxyBase}/qx/notes/organize`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          instruction: instruction.trim(),
          paths: scope === 'note' && activePath ? [activePath] : null,
        }),
        signal: abort.signal,
      });
      const payload = (await response.json()) as { ok: boolean; result?: string; error?: string };
      if (!payload.ok) throw new Error(payload.error ?? `HTTP ${response.status}`);
      result = payload.result ?? '';
      phase = 'done';
    } catch (cause) {
      if (cause instanceof DOMException && cause.name === 'AbortError') {
        phase = 'idle';
        error = '已取消';
      } else {
        phase = 'error';
        error = cause instanceof Error ? cause.message : String(cause);
      }
    } finally {
      if (timer !== null) clearInterval(timer);
      timer = null;
      abort = null;
    }
  }
</script>

{#if open}
  <aside class="flex w-80 shrink-0 flex-col gap-[var(--qx-space-2)] overflow-y-auto border-l border-line bg-surface p-[var(--qx-space-3)]">
    <div class="flex items-center">
      <h3 class="flex-1 text-[length:var(--qx-text-sm)] font-medium text-fg">AI 整理</h3>
      <button
        class="qx-btn qx-btn-ghost rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-sm)]"
        onclick={onclose}
      >
        ✕
      </button>
    </div>

    {#if !proxyBase}
      <p class="text-[length:var(--qx-text-xs)] text-muted">需先启动 DSH 并部署笔记桥</p>
    {/if}

    <label class="flex items-center gap-1 text-[length:var(--qx-text-xs)] text-muted">
      范围
      <select class="qx-input flex-1 rounded-md py-0.5 text-xs" bind:value={scope}>
        <option value="note">当前篇</option>
        <option value="all">全库</option>
      </select>
    </label>

    <textarea
      class="h-16 shrink-0 resize-y rounded-[var(--qx-radius-md)] border border-line bg-bg px-2 py-1 text-[length:var(--qx-text-xs)] leading-relaxed"
      placeholder="整理指令，如：合并重复条目成一篇清单"
      bind:value={instruction}
    ></textarea>

    {#if running}
      <div class="flex items-center gap-[var(--qx-space-2)] text-[length:var(--qx-text-xs)] text-muted">
        <svg class="size-3.5 animate-spin text-accent" viewBox="0 0 24 24" fill="none" aria-hidden="true">
          <circle cx="12" cy="12" r="9" stroke="currentColor" stroke-opacity="0.25" stroke-width="3" />
          <path d="M21 12a9 9 0 00-9-9" stroke="currentColor" stroke-width="3" stroke-linecap="round" />
        </svg>
        <span class="flex-1">{stageHint} · {elapsed}s</span>
        <button class="qx-btn qx-btn-outline rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-xs" onclick={cancel}>取消</button>
      </div>
    {:else}
      <button
        class="qx-btn qx-btn-primary rounded-[var(--qx-radius-md)] px-2.5 py-1 text-[length:var(--qx-text-xs)]"
        disabled={!proxyBase}
        onclick={() => void run()}
      >
        生成
      </button>
    {/if}

    {#if error}
      <p class="text-[length:var(--qx-text-xs)] text-danger">{error}</p>
    {/if}

    {#if phase === 'done' || result}
      <textarea
        class="min-h-32 flex-1 resize-y rounded-[var(--qx-radius-md)] border border-line bg-bg px-2 py-1 font-mono text-[length:var(--qx-text-xs)] leading-relaxed"
        aria-label="整理结果"
        bind:value={result}
      ></textarea>
      <div class="flex flex-wrap gap-[var(--qx-space-1)]">
        <button
          class="qx-btn qx-btn-primary rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]"
          disabled={!activePath || !result.trim()}
          onclick={() => onapply(result)}
        >
          应用到当前篇
        </button>
        <button
          class="qx-btn qx-btn-outline rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]"
          disabled={!canUndo}
          onclick={onundo}
        >
          撤销
        </button>
        <button
          class="qx-btn qx-btn-outline rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-xs)]"
          disabled={!result.trim()}
          onclick={() => onsaveas(result)}
        >
          存为笔记
        </button>
      </div>
    {/if}
  </aside>
{/if}