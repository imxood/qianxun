<script lang="ts">
  /** 单行输入弹层（B4 文件夹新建/重命名）：与 ConfirmDialog 同焦点陷阱，
   *  打开时焦点落输入框并全选；Enter 确认，busy 时禁止一切关闭途径。 */
  let {
    open,
    title,
    value = '',
    placeholder = '',
    confirmLabel,
    busy = false,
    onConfirm,
    onClose,
  }: {
    open: boolean;
    title: string;
    value?: string;
    placeholder?: string;
    confirmLabel: string;
    busy?: boolean;
    onConfirm: (value: string) => void;
    onClose: () => void;
  } = $props();

  let panel = $state<HTMLDivElement>();
  let input = $state<HTMLInputElement>();
  let draft = $state('');

  $effect(() => {
    if (open) {
      draft = value;
      // 等 DOM 挂载后聚焦并全选，便于直接覆盖输入。
      queueMicrotask(() => {
        input?.focus();
        input?.select();
      });
    }
  });

  function submit(): void {
    if (!busy) onConfirm(draft);
  }

  function onKeydown(e: KeyboardEvent): void {
    if (e.key === 'Escape') {
      if (!busy) onClose();
      return;
    }
    if (e.key !== 'Tab' || !panel) return;
    const items = [
      ...panel.querySelectorAll<HTMLElement>('input:not(:disabled), button:not(:disabled)'),
    ];
    const first = items[0];
    const last = items[items.length - 1];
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
      <div class="px-5 py-4">
        <input
          bind:this={input}
          bind:value={draft}
          class="focus-ring w-full rounded-lg border border-line bg-base px-3 py-2 text-[13px]"
          {placeholder}
          aria-label={title}
          disabled={busy}
          onkeydown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              submit();
            }
          }}
        />
      </div>
      <footer class="flex justify-end gap-2.5 border-t border-line px-5 py-3.5">
        <button class="btn btn-ghost btn-sm focus-ring" disabled={busy} onclick={onClose}>
          取消
        </button>
        <button class="btn btn-sm focus-ring" disabled={busy} onclick={submit}>
          {busy ? '处理中…' : confirmLabel}
        </button>
      </footer>
    </div>
  </div>
{/if}