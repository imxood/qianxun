<script lang="ts">
  /**
   * 同步状态徽标（B4 契约⑦）：notes 与 remote 页共用。
   * 配色与 RemotePage 原徽标一致；lastError 走 tooltip。
   */
  import type { RemoteSyncStatus } from '../lib/ipc/contract';
  import { syncStateLabel } from '../lib/notes/sync';

  let { status }: { status: RemoteSyncStatus | null } = $props();

  const state = $derived(status?.state ?? 'off');
  const tone = $derived(
    state === 'idle'
      ? 'bg-accent-soft text-accent'
      : state === 'error'
        ? 'text-danger'
        : 'bg-surface text-muted',
  );
</script>

<span class="qx-badge {tone}" title={status?.lastError ?? undefined}>
  {syncStateLabel(state)}
</span>