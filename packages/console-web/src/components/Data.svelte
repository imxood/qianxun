<script lang="ts">
  import { api, type KvEntry, type KvValue } from '../lib/api';
  import { bytes, relativeTime, stamp } from '../lib/fmt';
  import { startPolling } from '../lib/poll';

  /** KV 只读浏览（B3）：白名单命名空间由服务端过滤，这里只列表 + 查看。 */
  const POLL_MS = 3000;

  let entries = $state<KvEntry[]>([]);
  let loaded = $state(false);
  let failure = $state('');
  let lastSync = $state(0);
  let namespaceFilter = $state('');
  let selected = $state<KvValue | null>(null);
  let selectedKey = $state('');
  let detailFailure = $state('');

  async function refresh(): Promise<void> {
    try {
      entries = (await api.kvList()).entries;
      lastSync = Date.now();
      failure = '';
    } catch (cause) {
      failure = cause instanceof Error ? cause.message : '数据读取失败';
    } finally {
      loaded = true;
    }
  }

  $effect(() => startPolling(() => void refresh(), POLL_MS));

  const liveSeconds = $derived(lastSync ? Math.floor((Date.now() - lastSync) / 1000) : 0);
  const namespaces = $derived([...new Set(entries.map((entry) => entry.namespace))].sort());
  const visible = $derived(
    namespaceFilter ? entries.filter((entry) => entry.namespace === namespaceFilter) : entries,
  );

  async function openEntry(entry: KvEntry): Promise<void> {
    const identity = `${entry.namespace}/${entry.key}`;
    selectedKey = identity;
    detailFailure = '';
    try {
      const value = await api.kvGet(entry.namespace, entry.key);
      // 轮询期间可能又点了别的行：只认最后一次选择。
      if (selectedKey === identity) selected = value;
    } catch (cause) {
      if (selectedKey === identity) {
        selected = null;
        detailFailure = cause instanceof Error ? cause.message : '读取失败';
      }
    }
  }
</script>

<div class="pagehead">
  <div class="flex items-center gap-3">
    <h1>数据</h1>
    <span class="live-pill">
      <span class="dot {failure ? 'dot-warn' : 'dot-on'}"></span>
      {#if failure}连接中断{:else}live · {liveSeconds}s{/if}
    </span>
    <span class="cell-sub">只读</span>
  </div>
  <select
    class="btn btn-ghost btn-sm appearance-none focus-ring"
    aria-label="命名空间"
    value={namespaceFilter}
    onchange={(e) => (namespaceFilter = e.currentTarget.value)}
  >
    <option value="">全部命名空间</option>
    {#each namespaces as namespace (namespace)}
      <option value={namespace}>{namespace}</option>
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
{:else if visible.length === 0}
  <div class="card px-6 py-14 text-center">
    <div class="text-[15px] font-semibold">没有同步数据</div>
    <button class="btn btn-ghost focus-ring mt-5" onclick={() => void refresh()}>刷新</button>
  </div>
{:else}
  <div class="grid grid-cols-[1fr_360px] gap-4 max-[900px]:grid-cols-1">
    <div class="card overflow-hidden">
      <table>
        <thead>
          <tr>
            <th class="text-left">命名空间 / 键</th>
            <th class="text-right">rev</th>
            <th class="text-right">大小</th>
            <th class="text-left">更新</th>
          </tr>
        </thead>
        <tbody>
          {#each visible as entry (`${entry.namespace}/${entry.key}`)}
            <tr
              class="cursor-pointer hover:bg-surface2/50 {selectedKey ===
              `${entry.namespace}/${entry.key}`
                ? 'bg-surface2/50'
                : ''}"
              onclick={() => void openEntry(entry)}
            >
              <td class="wrap">
                <div class="font-mono text-[12.5px]">{entry.key}</div>
                <div class="cell-sub font-mono">{entry.namespace}</div>
              </td>
              <td class="text-right font-mono tabular-nums text-muted">{entry.rev}</td>
              <td class="text-right font-mono tabular-nums text-muted">{bytes(entry.size)}</td>
              <td>
                <div>{relativeTime(entry.updatedAt)}</div>
                <div class="cell-sub font-mono">{entry.updatedBy}</div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>

    <div class="card h-fit p-4">
      {#if detailFailure}
        <div class="text-[13px] text-warn" role="alert">{detailFailure}</div>
      {:else if selected}
        <div class="flex items-start justify-between gap-2">
          <div class="min-w-0">
            <div class="truncate font-mono text-[13px]">{selected.key}</div>
            <div class="cell-sub font-mono">{selected.namespace}</div>
          </div>
          <button
            class="focus-ring rounded px-1 text-xs text-muted hover:text-fg"
            onclick={() => {
              selected = null;
              selectedKey = '';
            }}>关闭</button
          >
        </div>
        <div class="cell-sub mt-2">
          rev {selected.rev} · {stamp(selected.updatedAt)} · {selected.updatedBy}{selected.deleted
            ? ' · 已删除'
            : ''}
        </div>
        <pre
          class="mt-3 max-h-[420px] overflow-auto rounded-lg bg-black/30 p-3 font-mono text-[12px] leading-[1.7] whitespace-pre-wrap break-all">{JSON.stringify(
            selected.value,
            null,
            2,
          )}</pre>
      {:else}
        <div class="py-10 text-center text-[13px] text-muted">点左侧条目查看内容</div>
      {/if}
    </div>
  </div>
{/if}
