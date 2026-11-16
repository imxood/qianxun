<script lang="ts">
  /** 破坏性操作二次确认弹层（docs/34 §4.2 + §4.4 焦点陷阱）。
   *  状态由父组件持有；打开时焦点落在「取消」（安全侧），busy 时禁止一切关闭途径。 */
  let {
    open,
    title,
    body,
    confirmLabel,
    busy = false,
    onConfirm,
    onClose,
  }: {
    open: boolean;
    title: string;
    body: string;
    confirmLabel: string;
    busy?: boolean;
    onConfirm: () => void;
    onClose: () => void;
  } = $props();

  let panel = $state<HTMLDivElement>();

  $effect(() => {
    if (open && panel) panel.querySelector('button')?.focus();
  });

  function onKeydown(e: KeyboardEvent): void {
    if (e.key === 'Escape') {
      if (!busy) onClose();
      return;
    }
    if (e.key !== 'Tab' || !panel) return;
    const buttons = [...panel.querySelectorAll<HTMLButtonElement>('button:not(:disabled)')];
    const first = buttons[0];
    const last = buttons[buttons.length - 1];
    if (!first || !last) return;
    const active = document.activeElement;
    const outside = !panel.contains(active);
    if (e.shiftKey && (active === first || outside)) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && (active === last || outside)) {
      e.preventDefault();
      first.focus();
    }
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-[rgba(7,10,16,.6)] p-4 backdrop-blur-[6px]"
    role="dialog"
    aria-modal="true"
    aria-label={title}
    tabindex="-1"
    onclick={(e) => {
      if (e.target === e.currentTarget && !busy) onClose();
    }}
    onkeydown={onKeydown}
  >
    <div
      bind:this={panel}
      class="w-[min(94vw,400px)] rounded-2xl border border-line-strong bg-surface shadow-[0_8px_24px_rgba(0,0,0,.45)]"
    >
      <header class="border-b border-line px-5 py-4">
        <h2 class="text-[15px] font-semibold">{title}</h2>
      </header>
      <div class="px-5 py-4 text-[13px] text-muted">{body}</div>
      <footer class="flex justify-end gap-2.5 border-t border-line px-5 py-3.5">
        <button class="btn btn-ghost btn-sm focus-ring" onclick={onClose}>取消</button>
        <button class="btn btn-danger btn-sm focus-ring" disabled={busy} onclick={onConfirm}>
          {busy ? '处理中…' : confirmLabel}
        </button>
      </footer>
    </div>
  </div>
{/if}
