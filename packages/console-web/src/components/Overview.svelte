<script lang="ts">
  import { api, ApiError, type Alert, type Overview, type OverviewInstance } from '../lib/api';
  import { bytes, isoDate, percent, relativeTime } from '../lib/fmt';
  import { startPolling } from '../lib/poll';
  import { toast } from '../lib/toast.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';

  /** 概览一次请求拿全部：KPI + 水位 + 实例 + 流量，分四个请求会让 3 秒轮询
   *  的 round-trip 数翻倍，且四份数据的时间戳对不齐。 */
  const POLL_MS = 3000;

  let data = $state<Overview | null>(null);
  let failure = $state('');
  let lastSync = $state(0);

  async function refresh(): Promise<void> {
    try {
      data = await api.overview();
      lastSync = Date.now();
      failure = '';
    } catch (cause) {
      failure = cause instanceof Error ? cause.message : '概览读取失败';
    }
  }

  $effect(() => startPolling(() => void refresh(), POLL_MS));

  const liveSeconds = $derived(lastSync ? Math.floor((Date.now() - lastSync) / 1000) : 0);
  const offlineCount = $derived(data ? data.instances.filter((i) => !i.online).length : 0);
  /** 柱高按峰值归一：24 桶里有一段尖峰时，其余桶才不会压成一条线。
   *  peak 兜底 1 是给除法用的；peakBytes 是给人看的（没有流量就不该显示「峰值 1 B/h」）。 */
  const peakBytes = $derived(
    data ? Math.max(0, ...data.traffic.interactive, ...data.traffic.other) : 0,
  );
  const peak = $derived(Math.max(1, peakBytes));

  function meter(level: number, cap: number): { width: string; warn: boolean } {
    const ratio = cap > 0 ? level / cap : 0;
    return { width: `${Math.min(100, Math.max(0, ratio * 100))}%`, warn: ratio > 0.6 };
  }

  // 真·断开（docs/34 §3 P0）：二次确认后调 API 击杀会话。断开不是吊销，
  // 客户端可能自动重连，所以确认文案必须说清后果。
  let disconnectTarget = $state<OverviewInstance | null>(null);
  let disconnecting = $state(false);

  async function confirmDisconnect(): Promise<void> {
    const target = disconnectTarget;
    if (!target || disconnecting) return;
    disconnecting = true;
    try {
      await api.disconnectInstance(target.id);
      toast(`${target.name} 已断开`, 'ok');
      disconnectTarget = null;
      void refresh();
    } catch (cause) {
      // 401 由 App 统一提示并回登录页，这里不再重复 toast。
      if (!(cause instanceof ApiError && cause.status === 401)) {
        toast(cause instanceof Error ? cause.message : '断开失败', 'fail');
      }
    } finally {
      disconnecting = false;
    }
  }

  // ---- 告警位（B3）：数据全部来自 overview.alerts，文案只说事实 + 一个动作 ----
  function alertText(alert: Alert): string {
    switch (alert.kind) {
      case 'instance-offline':
        return `${alert.name} 离线中`;
      case 'token-expired':
        return `${alert.name} 令牌已过期`;
      case 'token-expiring':
        return `${alert.name} 令牌 ${alert.daysLeft} 天后到期`;
      case 'reconnects':
        return `${alert.name} 24h 内上线 ${alert.count} 次`;
      case 'cert-expiring':
        return `证书 ${alert.daysLeft} 天后到期`;
    }
  }

  // ---- 实例令牌轮换（B3）：对话框两步——确认后果 → 明文只回一次 ----
  let rotateTarget = $state<OverviewInstance | null>(null);
  let rotateDays = $state('');
  let rotating = $state(false);
  let rotated = $state<{ name: string; token: string; expiresAt: number | null } | null>(null);
  let rotatePanel = $state<HTMLDivElement>();

  $effect(() => {
    if (rotateTarget && rotatePanel) {
      // 结果页焦点落在「复制」，输入页落在天数输入框。
      const selector = rotated ? 'button' : 'input';
      rotatePanel.querySelector<HTMLElement>(selector)?.focus();
    }
  });

  function openRotate(instance: OverviewInstance): void {
    rotateTarget = instance;
    rotateDays = '';
    rotated = null;
  }

  function rotateById(id: string): void {
    const instance = data?.instances.find((i) => i.id === id);
    if (instance) openRotate(instance);
  }

  function closeRotate(): void {
    rotateTarget = null;
    rotated = null;
  }

  async function confirmRotate(): Promise<void> {
    const target = rotateTarget;
    if (!target || rotating) return;
    const days = rotateDays.trim() === '' ? undefined : Number(rotateDays);
    if (days !== undefined && (!Number.isInteger(days) || days <= 0)) {
      toast('有效期需为正整数天', 'fail');
      return;
    }
    rotating = true;
    try {
      const result = await api.rotateInstance(target.id, days);
      rotated = { name: target.name, token: result.token, expiresAt: result.expiresAt };
      void refresh();
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.status === 401)) {
        toast(cause instanceof Error ? cause.message : '轮换失败', 'fail');
      }
    } finally {
      rotating = false;
    }
  }

  async function copyRotated(): Promise<void> {
    if (!rotated) return;
    try {
      await navigator.clipboard.writeText(rotated.token);
      toast('已复制', 'ok');
    } catch {
      toast('复制失败，请手动选择', 'fail');
    }
  }
</script>

<div class="pagehead">
  <h1>概览</h1>
  <div class="flex items-center gap-3">
    {#if data}
      <span class="font-mono text-xs text-muted"
        >v{data.server.version}{data.server.commit ? ` · ${data.server.commit}` : ''}</span
      >
    {/if}
    <span class="live-pill">
      <span class="dot {failure ? 'dot-warn' : 'dot-on'}"></span>
      {#if failure}连接中断{:else}live · {liveSeconds}s{/if}
    </span>
  </div>
</div>

{#if failure}
  <div
    class="mb-4 rounded-lg border border-warn/45 bg-warn/10 px-3 py-2.5 text-[13px] text-warn"
    role="alert"
  >
    连接中断，正在重试——下方数据可能已过期。
  </div>
{/if}

{#if data && data.alerts.length > 0}
  <div class="mb-4 grid gap-2">
    {#each data.alerts as alert (`${alert.kind}:${alert.instanceId ?? ''}`)}
      {@const tone =
        alert.kind === 'token-expired'
          ? 'border-danger/45 bg-danger/10 text-danger'
          : alert.kind === 'instance-offline'
            ? 'border-line bg-surface text-muted'
            : 'border-warn/45 bg-warn/10 text-warn'}
      <div
        class="flex items-center justify-between gap-3 rounded-lg border px-3 py-2.5 text-[13px] {tone}"
        role="alert"
      >
        <span>{alertText(alert)}</span>
        {#if (alert.kind === 'token-expired' || alert.kind === 'token-expiring') && alert.instanceId}
          <button
            class="btn btn-sm focus-ring {alert.kind === 'token-expired'
              ? 'btn-danger'
              : 'btn-ghost'}"
            onclick={() => rotateById(alert.instanceId!)}>轮换令牌</button
          >
        {/if}
      </div>
    {/each}
  </div>
{/if}

{#if !data}
  <div class="card p-8 text-center text-sm text-muted">加载中…</div>
{:else}
  <div class="grid grid-cols-[repeat(auto-fit,minmax(190px,1fr))] gap-4">
    <div class="card p-4">
      <div class="text-xs text-muted">
        <span class="dot mr-2 {data.kpi.instancesOnline > 0 ? 'dot-on' : 'dot-off'}"></span>在线实例
      </div>
      <div class="mt-1.5 text-[26px] font-semibold">
        {data.kpi.instancesOnline}<span class="text-sm text-muted">
          / {data.kpi.instancesTotal}</span
        >
      </div>
      {#if data.kpi.instancesOfflineFor != null}
        <div class="mt-1 text-xs text-warn">
          {offlineCount} 台离线 · {relativeTime(Date.now() / 1000 - data.kpi.instancesOfflineFor)}
        </div>
      {/if}
    </div>
    <div class="card p-4">
      <div class="text-xs text-muted">活跃设备 · 1h</div>
      <div class="mt-1.5 text-[26px] font-semibold">{data.kpi.activeDevices}</div>
    </div>
    <div class="card p-4">
      <div class="text-xs text-muted">流量 · 24h</div>
      <div class="mt-1.5 text-[26px] font-semibold">{bytes(data.kpi.bytes24h)}</div>
    </div>
    <div class="card p-4">
      <div class="text-xs text-muted">限流 · 24h</div>
      <div class="mt-1.5 text-[26px] font-semibold">{data.kpi.throttled24h}</div>
      <div class="mt-1 text-xs text-accent">交互 {data.kpi.interactiveThrottled24h} 次</div>
    </div>
  </div>

  <div class="card mt-4 p-4">
    <div
      class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5 max-[560px]:flex-col max-[560px]:items-start"
    >
      <b class="text-sm">水位</b>
      <span class="text-xs text-muted"
        >超限时 批量限流 · 页面排队 · <span class="text-accent">交互不断</span></span
      >
    </div>
    <div class="mt-3 grid grid-cols-4 gap-x-8 gap-y-3 max-[900px]:grid-cols-2">
      {#each [{ label: '交互', key: 'interactive' }, { label: '页面', key: 'page' }, { label: '批量', key: 'bulk' }, { label: '带宽', key: 'bandwidth' }] as row (row.key)}
        {@const slot = data.waterline[row.key as keyof typeof data.waterline]}
        {@const bar = meter(slot.level, slot.cap)}
        <div class="gov-row">
          <span class="w-[64px] text-muted">{row.label}</span>
          <div class="meter"><i class:w-warn={bar.warn} style="width:{bar.width}"></i></div>
          <span class="font-mono tabular-nums">
            <!-- 带宽是「桶余量」的百分比，不是字节：M2 没有时间序列的字节语义，
                 而桶快见底这件事必须一眼可见（docs/20 §4.3）。 -->
            {row.key === 'bandwidth' ? `${slot.level}% / 100%` : `${slot.level} / ${slot.cap}`}
          </span>
        </div>
      {/each}
    </div>
  </div>

  <div class="mt-4 grid grid-cols-[2fr_1fr] items-start gap-4 max-[900px]:grid-cols-1">
    <div class="card overflow-hidden">
      <div class="flex items-center justify-between border-b border-line px-4 py-3">
        <b class="text-sm">实例与使用</b>
      </div>
      {#if data.instances.length === 0}
        <div class="px-6 py-10 text-center text-[13px] leading-[1.9] text-muted">
          还没有实例。<br />在千寻桌面端里填入这里的服务端地址即可接入。
        </div>
      {:else}
        <table>
          <thead>
            <tr>
              <th class="text-left">实例</th>
              <th class="text-left">版本</th>
              <th class="text-left">连接</th>
              <th class="text-left">设备</th>
              <th class="text-right">流量 · 1h</th>
              <th class="text-right">治理</th>
              <th class="text-left">令牌</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {#each data.instances as instance (instance.id)}
              <tr class="hover:bg-surface2/50 {instance.online ? '' : 'row-off'}">
                <td class="wrap">
                  <div class="flex items-center">
                    <span class="dot mr-2 {instance.online ? 'dot-on' : 'dot-off'}"></span>
                    <div>
                      <div class="font-medium">{instance.name}</div>
                      <div class="cell-sub font-mono">{instance.id}</div>
                    </div>
                  </div>
                </td>
                <td class="text-muted">{instance.version ?? '—'}</td>
                <td
                  >{instance.online
                    ? `${Math.floor((instance.connectedFor ?? 0) / 3600)} 小时`
                    : `离线 ${relativeTime(Date.now() / 1000 - (instance.connectedFor ?? 0))}`}</td
                >
                <td class="wrap"
                  >{instance.devices.length > 0 ? instance.devices.join(' · ') : '（出站拉取）'}</td
                >
                <td class="text-right font-mono tabular-nums"
                  >{instance.bytes1h > 0 ? bytes(instance.bytes1h) : '—'}</td
                >
                <td class="text-right">
                  {#if !instance.online}
                    <span class="tag tag-off">离线</span>
                  {:else if instance.status === 'limited'}
                    <span class="tag tag-warn">批量受限</span>
                  {:else}
                    <span class="tag tag-ok">正常</span>
                  {/if}
                </td>
                <td class="text-muted">
                  {#if instance.expiresAt == null}
                    不过期
                  {:else if instance.expiresAt <= Date.now() / 1000}
                    <span class="tag tag-warn">已过期</span>
                  {:else}
                    {isoDate(instance.expiresAt)}
                  {/if}
                </td>
                <td class="text-right whitespace-nowrap">
                  <button
                    class="btn btn-ghost btn-sm focus-ring"
                    onclick={() => openRotate(instance)}>轮换</button
                  >
                  {#if instance.online}
                    <button
                      class="btn btn-danger btn-sm focus-ring ml-1.5"
                      onclick={() => (disconnectTarget = instance)}>断开</button
                    >
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </div>

    <div class="card p-4">
      <div class="flex items-center justify-between">
        <b class="text-sm">流量 · 24h</b>
        <div class="flex gap-3.5 text-xs text-muted">
          <span><i class="mb-px mr-1.5 inline-block h-2 w-2 rounded-sm bg-accent"></i>交互</span>
          <span><i class="mb-px mr-1.5 inline-block h-2 w-2 rounded-sm bg-info"></i>页面/批量</span>
        </div>
      </div>
      <div class="mt-3 flex h-[190px] items-end gap-1">
        {#each data.traffic.interactive as value, i (i)}
          <span
            class="bar {data.traffic.other[i] && data.traffic.other[i]! > value ? 'bar-b' : ''}"
            style="height:{Math.max(2, (value / peak) * 100)}%"
            title="交互 {bytes(value)} · 页面/批量 {bytes(data.traffic.other[i] ?? 0)}"
          ></span>
        {/each}
      </div>
      <div class="cell-sub mt-1">
        {#if peakBytes > 0}
          峰值 {bytes(peakBytes)}/h · 共 {percent(data.kpi.bytes24h / Math.max(1, peakBytes * 24))} 配额
        {:else}
          暂无流量
        {/if}
      </div>
    </div>
  </div>
{/if}

<ConfirmDialog
  open={disconnectTarget !== null}
  title="断开实例"
  body={disconnectTarget ? `将断开「${disconnectTarget.name}」的连接，客户端可能自动重连。` : ''}
  confirmLabel="断开"
  busy={disconnecting}
  onConfirm={() => void confirmDisconnect()}
  onClose={() => (disconnectTarget = null)}
/>

{#if rotateTarget}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-[rgba(7,10,16,.6)] p-4 backdrop-blur-[6px]"
    role="dialog"
    aria-modal="true"
    aria-label="轮换实例令牌"
    tabindex="-1"
    onclick={(e) => {
      if (e.target === e.currentTarget && !rotating) closeRotate();
    }}
    onkeydown={(e) => {
      if (e.key === 'Escape' && !rotating) closeRotate();
    }}
  >
    <div
      bind:this={rotatePanel}
      class="w-[min(94vw,440px)] rounded-2xl border border-line-strong bg-surface shadow-[0_8px_24px_rgba(0,0,0,.45)]"
    >
      <header class="border-b border-line px-5 py-4">
        <h2 class="text-[15px] font-semibold">轮换令牌 · {rotateTarget.name}</h2>
      </header>
      {#if rotated}
        <div class="px-5 py-4 text-[13px]">
          <div class="text-muted">新令牌只显示这一次。</div>
          <div
            class="mt-2 rounded-lg border border-warn/45 bg-warn/10 px-3 py-2 font-mono text-xs break-all"
          >
            {rotated.token}
          </div>
          <div class="mt-2 text-xs text-muted">
            {rotated.expiresAt == null ? '不过期' : `有效期至 ${isoDate(rotated.expiresAt)}`}
          </div>
        </div>
        <footer class="flex justify-end gap-2.5 border-t border-line px-5 py-3.5">
          <button class="btn btn-ghost btn-sm focus-ring" onclick={() => void copyRotated()}
            >复制</button
          >
          <button class="btn btn-primary btn-sm focus-ring" onclick={closeRotate}>完成</button>
        </footer>
      {:else}
        <div class="px-5 py-4 text-[13px]">
          <label class="text-muted" for="rotate-ttl">有效期（天）</label>
          <input
            id="rotate-ttl"
            class="focus-ring mt-1.5 w-full rounded-lg border border-line bg-bg px-3 py-2 text-[13px]"
            type="number"
            min="1"
            placeholder="留空 = 不过期"
            bind:value={rotateDays}
          />
          <div class="mt-2 text-xs text-muted">旧令牌立即失效，在线连接会被断开。</div>
        </div>
        <footer class="flex justify-end gap-2.5 border-t border-line px-5 py-3.5">
          <button class="btn btn-ghost btn-sm focus-ring" onclick={closeRotate}>取消</button>
          <button
            class="btn btn-primary btn-sm focus-ring"
            disabled={rotating}
            onclick={() => void confirmRotate()}>{rotating ? '处理中…' : '轮换'}</button
          >
        </footer>
      {/if}
    </div>
  </div>
{/if}
