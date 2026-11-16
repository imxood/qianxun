<script lang="ts">
  /**
   * 文件预览窗格（B3 任务 2）：文本前 200 行 / markdown 渲染 / 图片 / 二进制元数据。
   * 数据来自 search_read_file（护栏：仅当前搜索根内）。光标移动有 120ms 防抖，
   * seq 守卫丢弃过期响应。
   */
  import { marked } from 'marked';
  import { call } from '../../lib/ipc';
  import type { FilePreview } from '../../lib/ipc/contract';
  import { formatBytes, formatTime } from './format';
  import { openFile } from './locate';

  let { path }: { path: string | null } = $props();

  let preview = $state<FilePreview | null>(null);
  let error = $state('');
  let loading = $state(false);
  let seq = 0;

  $effect(() => {
    const target = path;
    const token = ++seq;
    preview = null;
    error = '';
    if (!target) {
      loading = false;
      return;
    }
    loading = true;
    const timer = setTimeout(() => {
      void call<FilePreview>('search_read_file', { path: target })
        .then((result) => {
          if (token !== seq) return;
          preview = result;
          loading = false;
        })
        .catch((cause: unknown) => {
          if (token !== seq) return;
          error = cause instanceof Error ? cause.message : String(cause);
          loading = false;
        });
    }, 120);
    return () => clearTimeout(timer);
  });

  const name = $derived(path ? (path.split(/[\\/]/).pop() ?? path) : '');
  const markdownHtml = $derived(
    preview?.kind === 'markdown' && preview.content
      ? (marked.parse(preview.content, { async: false }) as string)
      : '',
  );
</script>

<div class="qx-card flex max-h-[70vh] flex-col p-qx-3" data-testid="file-preview">
  {#if !path}
    <p class="py-qx-6 text-center text-qx-sm text-muted">选择文件以预览</p>
  {:else}
    <div class="flex items-center gap-qx-2 border-b border-line/60 pb-qx-2">
      <span class="min-w-0 flex-1 truncate font-mono text-qx-sm" title={path}>{name}</span>
      <button class="qx-btn qx-btn-ghost qx-btn-sm shrink-0" onclick={() => openFile(path)}>
        打开
      </button>
    </div>
    <div class="min-h-0 flex-1 overflow-auto pt-qx-2">
      {#if loading}
        <p class="py-qx-4 text-center text-qx-sm text-muted">加载中…</p>
      {:else if error}
        <p class="text-qx-sm text-danger">{error}</p>
      {:else if preview}
        {#if preview.kind === 'image' && preview.dataUrl}
          <img
            src={preview.dataUrl}
            alt={name}
            class="mx-auto max-h-80 w-full rounded-qx-md object-contain"
          />
        {:else if preview.kind === 'markdown'}
          <!-- markdown 渲染沿用 NotesPage 先例（marked，无 DOMPurify；内容来自本机文件）。 -->
          <div class="preview-md text-qx-sm leading-relaxed">{@html markdownHtml}</div>
        {:else if preview.kind === 'text'}
          <pre
            class="whitespace-pre-wrap break-all font-mono text-qx-xs leading-relaxed">{preview.content}</pre>
        {:else}
          <p class="py-qx-4 text-center text-qx-sm text-muted">二进制文件，无法预览</p>
        {/if}
        {#if preview.truncated}
          <p class="mt-qx-2 text-qx-xs text-muted">内容已截断，完整内容请打开文件</p>
        {/if}
      {/if}
    </div>
    {#if preview}
      <p class="border-t border-line/60 pt-qx-2 text-qx-xs text-muted">
        {formatBytes(preview.size)} · {formatTime(preview.mtime)}
      </p>
    {/if}
  {/if}
</div>

<style>
  .preview-md :global(h1),
  .preview-md :global(h2),
  .preview-md :global(h3) {
    font-weight: 600;
    margin: 0.6em 0 0.3em;
  }
  .preview-md :global(h1) {
    font-size: 1.25em;
  }
  .preview-md :global(h2) {
    font-size: 1.1em;
  }
  .preview-md :global(p),
  .preview-md :global(ul),
  .preview-md :global(ol) {
    margin: 0.4em 0;
  }
  .preview-md :global(ul),
  .preview-md :global(ol) {
    padding-left: 1.4em;
    list-style: revert;
  }
  .preview-md :global(code) {
    font-family: var(--font-mono);
    font-size: 0.9em;
    background: var(--qx-bg);
    border-radius: 4px;
    padding: 0.1em 0.3em;
  }
  .preview-md :global(pre) {
    background: var(--qx-bg);
    border-radius: 8px;
    padding: 0.6em;
    overflow-x: auto;
  }
  .preview-md :global(pre code) {
    background: none;
    padding: 0;
  }
  .preview-md :global(blockquote) {
    border-left: 3px solid var(--qx-line);
    padding-left: 0.8em;
    color: var(--qx-muted);
    margin: 0.4em 0;
  }
  .preview-md :global(a) {
    color: var(--qx-accent);
    text-decoration: underline;
  }
  .preview-md :global(img) {
    max-width: 100%;
  }
  .preview-md :global(table) {
    border-collapse: collapse;
  }
  .preview-md :global(th),
  .preview-md :global(td) {
    border: 1px solid var(--qx-line);
    padding: 0.2em 0.5em;
  }
</style>
