<script lang="ts">
  /**
   * 编辑器工具栏（B1 0.3）：标题 / 行内 / 块级 / 插入 / AI 分组。
   * 按钮与快捷键共用 onAction 派发；图片走 onImage（上传流程由页面持有）。
   */
  import type { EditorAction } from './markdownCommands';

  let {
    onAction,
    onImage,
    onOrganize,
    organizing = false,
    disabled = false,
  }: {
    onAction: (action: EditorAction) => void;
    onImage: () => void;
    onOrganize: () => void;
    organizing?: boolean;
    disabled?: boolean;
  } = $props();

  const btn =
    'qx-btn qx-btn-ghost rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-sm)] leading-5';
</script>

<div
  class="flex min-h-9 flex-wrap items-center gap-0.5 border-b border-line bg-surface px-[var(--qx-space-2)] py-1"
  role="toolbar"
  aria-label="编辑工具"
>
  <button class={btn} {disabled} title="一级标题" onclick={() => onAction({ kind: 'heading', level: 1 })}>H1</button>
  <button class={btn} {disabled} title="二级标题" onclick={() => onAction({ kind: 'heading', level: 2 })}>H2</button>
  <button class={btn} {disabled} title="三级标题" onclick={() => onAction({ kind: 'heading', level: 3 })}>H3</button>

  <span class="mx-1 h-4 w-px bg-line" aria-hidden="true"></span>

  <button class="{btn} font-bold" {disabled} title="加粗 Ctrl+B" onclick={() => onAction({ kind: 'bold' })}>B</button>
  <button class="{btn} italic" {disabled} title="斜体 Ctrl+I" onclick={() => onAction({ kind: 'italic' })}>I</button>
  <button class="{btn} line-through" {disabled} title="删除线" onclick={() => onAction({ kind: 'strike' })}>S</button>
  <button class={btn} {disabled} title="行内代码" onclick={() => onAction({ kind: 'code' })}>`</button>

  <span class="mx-1 h-4 w-px bg-line" aria-hidden="true"></span>

  <button class={btn} {disabled} title="无序列表" onclick={() => onAction({ kind: 'bullet' })}>•≡</button>
  <button class={btn} {disabled} title="有序列表" onclick={() => onAction({ kind: 'ordered' })}>1.</button>
  <button class={btn} {disabled} title="任务列表" onclick={() => onAction({ kind: 'task' })}>☑</button>
  <button class={btn} {disabled} title="引用" onclick={() => onAction({ kind: 'quote' })}>❝</button>
  <button class={btn} {disabled} title="代码块" onclick={() => onAction({ kind: 'codeblock' })}>{'{ }'}</button>

  <span class="mx-1 h-4 w-px bg-line" aria-hidden="true"></span>

  <button class={btn} {disabled} title="链接 Ctrl+K" onclick={() => onAction({ kind: 'link' })}>🔗</button>
  <button class={btn} {disabled} title="插入图片" onclick={onImage}>🖼</button>

  <span class="mx-1 h-4 w-px bg-line" aria-hidden="true"></span>

  <button
    class="qx-btn qx-btn-soft rounded-[var(--qx-radius-sm)] px-2 py-0.5 text-[length:var(--qx-text-sm)] leading-5"
    disabled={disabled || organizing}
    title="AI 整理本篇"
    onclick={onOrganize}
  >
    {organizing ? '整理中…' : 'AI 整理'}
  </button>
</div>