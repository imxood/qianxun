<script lang="ts">
  /**
   * 通用确认对话框（模态）。替代 `window.confirm`——WebView2 下原生
   * confirm 返回值不可靠（可能直接返回假值），且无法定制样式与文案。
   * Esc = 取消，Enter = 确认；点遮罩等效取消。
   * 焦点陷阱（B3）：打开聚焦确认按钮，Tab 在两个按钮间循环，关闭还原焦点。
   */
  import { tick } from 'svelte';

  let {
    open,
    title,
    message,
    confirmLabel = '确定',
    cancelLabel = '取消',
    danger = false,
    onconfirm,
    oncancel,
  }: {
    open: boolean;
    title: string;
    message: string;
    confirmLabel?: string;
    cancelLabel?: string;
    danger?: boolean;
    onconfirm?: () => void;
    oncancel?: () => void;
  } = $props();

  let confirmBtn = $state<HTMLButtonElement | null>(null);
  let cancelBtn = $state<HTMLButtonElement | null>(null);
  let restoreFocus: HTMLElement | null = null;

  // 打开时聚焦确认按钮并记录原焦点；关闭时还原。
  $effect(() => {
    if (open) {
      restoreFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      void tick().then(() => confirmBtn?.focus());
    } else if (restoreFocus) {
      restoreFocus.focus();
      restoreFocus = null;
    }
  });

  function onKeydown(event: KeyboardEvent): void {
    if (!open) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      oncancel?.();
    } else if (event.key === 'Enter') {
      // preventDefault 避免聚焦按钮的原生 click 与这里重复触发。
      event.preventDefault();
      onconfirm?.();
    } else if (event.key === 'Tab') {
      // 焦点陷阱：两个按钮间循环，Tab 不外逃。
      event.preventDefault();
      const active = document.activeElement;
      if (event.shiftKey) {
        (active === cancelBtn ? confirmBtn : cancelBtn)?.focus();
      } else {
        (active === confirmBtn ? cancelBtn : confirmBtn)?.focus();
      }
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/40"
    role="presentation"
    onclick={() => oncancel?.()}
  >
    <div
      class="w-80 rounded-xl border border-line bg-surface p-4 shadow-xl"
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onclick={(event) => event.stopPropagation()}
    >
      <h3 class="text-sm font-medium text-fg">{title}</h3>
      <p class="mt-1.5 text-xs leading-5 text-muted">{message}</p>
      <div class="mt-4 flex justify-end gap-2">
        <button
          bind:this={cancelBtn}
          class="qx-btn qx-btn-ghost rounded-md px-3 py-1.5 text-xs"
          onclick={() => oncancel?.()}
        >
          {cancelLabel}
        </button>
        <button
          bind:this={confirmBtn}
          class="qx-btn rounded-md px-3 py-1.5 text-xs {danger
            ? 'qx-btn-danger'
            : 'qx-btn-primary'}"
          onclick={() => onconfirm?.()}
        >
          {confirmLabel}
        </button>
      </div>
    </div>
  </div>
{/if}
