<script lang="ts">
  /**
   * 远程页（一级入口，设计 §5.2；B3 任务 1 拆三分区）：
   * - 配对：服务器配对码（二维码 + 倒计时）/ 局域网配对设备。
   * - 连接状态：服务器配置 / fleet / 服务器设备 / 局域网网关 / 反代 / 自检。
   * - 同步：远程同步状态 / 信箱。
   * 功能不变，仅按职责重组；配对码倒计时替代原「5 分钟内有效」纯文案。
   */
  import { onMount } from 'svelte';
  import QRCode from 'qrcode';
  import { openUrl } from '@tauri-apps/plugin-opener';
  import { call } from '../../lib/ipc';
  import type {
    NetInterface,
    RemoteDevice,
    RemoteStatus,
    RemoteSyncStatus,
    SelfCheck,
    ServerDevice,
    ServerPairOffer,
    ServerStatus,
  } from '../../lib/ipc/contract';
  import { harness } from '../../stores/harness.svelte';
  import { settings } from '../../stores/settings.svelte';
  import { paletteIntents } from '../../lib/commandPalette/intents.svelte';
  import ConfirmDialog from '../../components/ConfirmDialog.svelte';
  import PromptDialog from '../../components/PromptDialog.svelte';
  import Switch from '../../components/Switch.svelte';

  // ---- 三分区（B3 任务 1）----
  type RemoteSection = 'pair' | 'connect' | 'sync';
  let section = $state<RemoteSection>('connect');
  const REMOTE_SECTIONS: Array<{ id: RemoteSection; label: string }> = [
    { id: 'pair', label: '配对' },
    { id: 'connect', label: '连接状态' },
    { id: 'sync', label: '同步' },
  ];

  let status = $state<RemoteStatus | null>(null);
  let interfaces = $state<NetInterface[]>([]);
  let bindIp = $state('');
  let portInput = $state('');
  let error = $state('');
  let selfCheck = $state<SelfCheck | null>(null);
  let checking = $state(false);

  let pairDialogOpen = $state(false);
  let pairUrl = $state('');
  let pairName = $state('');
  let pairCanvas: HTMLCanvasElement | null = $state(null);
  let revokeTarget: RemoteDevice | null = $state(null);

  // ---- 服务器（docs/19：单地址接入，手机经服务端访问本机）----
  let serverStatus = $state<ServerStatus | null>(null);
  let serverUrl = $state('');
  let serverId = $state('');
  let serverToken = $state('');
  let serverError = $state('');
  let serverSaving = $state(false);
  let serverPair = $state<ServerPairOffer | null>(null);
  let serverPairCanvas: HTMLCanvasElement | null = $state(null);
  let serverRevokeName: string | null = $state(null);
  let serverRevokeId = $state('');
  let serverConfigLoaded = $state(false);

  // ---- 配对码倒计时（B3 任务 1）----
  /** 局域网配对码 TTL：与 Rust gateway PAIR_CODE_TTL=300s 对齐（remote_pair 不返回 expiresAt，本地起算）。 */
  const LAN_PAIR_TTL_MS = 300_000;
  let nowMs = $state(Date.now());
  let lanPairExpiresAt = $state(0);
  /** 服务器配对码剩余毫秒（expiresAt 为 epoch 毫秒）。 */
  const serverPairRemaining = $derived(serverPair ? Math.max(0, serverPair.expiresAt - nowMs) : 0);
  const lanPairRemaining = $derived(pairUrl ? Math.max(0, lanPairExpiresAt - nowMs) : 0);

  function formatCountdown(ms: number): string {
    const total = Math.ceil(ms / 1000);
    const minutes = Math.floor(total / 60);
    const seconds = total % 60;
    return `${minutes}:${String(seconds).padStart(2, '0')}`;
  }

  // 设备按未删在前 + 配对时间倒序排。
  const devices = $derived(
    [...(settings.current?.remote.devices ?? [])].sort(
      (a, b) => Number(a.revoked) - Number(b.revoked) || b.createdAt - a.createdAt,
    ),
  );
  /** DSH 启动时的完整 URL（含 `?token=`），用来在系统浏览器打开。 */
  const dshUrl = $derived(harness.status.phase === 'ready' ? harness.status.url : '');
  const easytierAbsent = $derived(
    interfaces.length > 0 && !interfaces.some((item) => item.easytier),
  );
  const portValid = $derived(
    /^\d+$/.test(portInput) && Number(portInput) >= 1024 && Number(portInput) <= 65535,
  );

  onMount(() => {
    void harness.wire();
    void refresh();
    void loadInterfaces();
    void refreshServer();
    void refreshSync();
    const timer = setInterval(() => void refreshServer(), 10_000);
    const syncTimer = setInterval(() => void refreshSync(), 30_000);
    const tickTimer = setInterval(() => (nowMs = Date.now()), 1000);
    return () => {
      clearInterval(timer);
      clearInterval(syncTimer);
      clearInterval(tickTimer);
    };
  });

  // 命令面板「生成配对码」动作（B3 任务 3）：切到配对分区并执行对应配对。
  $effect(() => {
    const kind = paletteIntents.consumeRemotePair();
    if (kind === 'server') {
      section = 'pair';
      void createServerPair();
    } else if (kind === 'lan') {
      section = 'pair';
      pairDialogOpen = true;
    }
  });

  // 设置到达后回显（一次性；之后由控件事件维护草稿）。
  $effect(() => {
    if (settings.current && !portInput) {
      bindIp = settings.current.remote.bindIp;
      portInput = String(settings.current.remote.port);
    }
  });

  // 服务器设置回显（一次性；凭据只在编辑后经 server_configure 保存）。
  $effect(() => {
    if (settings.current && !serverConfigLoaded) {
      serverConfigLoaded = true;
      serverUrl = settings.current.server.url;
      serverId = settings.current.server.instanceId;
      serverToken = settings.current.server.instanceToken;
    }
  });

  $effect(() => {
    if (pairUrl && pairCanvas) {
      void QRCode.toCanvas(pairCanvas, pairUrl, { width: 180 });
    }
  });

  $effect(() => {
    if (serverPair && serverPairCanvas) {
      void QRCode.toCanvas(serverPairCanvas, serverPair.pairUrl, { width: 180 });
    }
  });

  async function refresh(): Promise<void> {
    try {
      status = await call<RemoteStatus>('remote_status');
    } catch {
      status = null;
    }
  }

  async function loadInterfaces(): Promise<void> {
    try {
      interfaces = await call<NetInterface[]>('remote_interfaces');
    } catch {
      interfaces = [];
    }
  }

  /** 任何配置变化即时保存：settings_save 自带 remote sync（指纹判定启停）。 */
  async function apply(patch: {
    enabled?: boolean;
    bindIp?: string;
    port?: number;
    proxyEnabled?: boolean;
    proxyAllowLan?: boolean;
  }): Promise<void> {
    error = '';
    try {
      await settings.update({ remote: patch });
      await refresh();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
  }

  function setBindIp(value: string): void {
    bindIp = value;
    void apply({ bindIp: value });
  }

  function setPort(): void {
    if (portValid) void apply({ port: Number(portInput) });
  }

  function toggleEnabled(value: boolean): void {
    void apply({ enabled: value });
  }

  function toggleProxy(value: boolean): void {
    void apply({ proxyEnabled: value });
  }

  function toggleProxyAllowLan(value: boolean): void {
    void apply({ proxyAllowLan: value });
  }

  /** 配对：设备记录 + 二维码 URL。Rust 侧 pair 自带 sync（新 token 即时生效）。 */
  async function pair(name: string): Promise<void> {
    error = '';
    pairDialogOpen = false;
    try {
      pairName = name;
      pairUrl = await call<string>('remote_pair', { name });
      lanPairExpiresAt = Date.now() + LAN_PAIR_TTL_MS;
      await refresh();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
  }

  function closePair(): void {
    pairUrl = '';
    pairName = '';
    lanPairExpiresAt = 0;
  }

  async function confirmRevoke(): Promise<void> {
    const target = revokeTarget;
    revokeTarget = null;
    if (!target) return;
    error = '';
    try {
      await call('remote_revoke', { id: target.id });
      await refresh();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
    }
  }

  async function runSelfCheck(): Promise<void> {
    checking = true;
    selfCheck = null;
    try {
      selfCheck = await call<SelfCheck>('remote_self_check');
    } catch (cause) {
      selfCheck = {
        ok: false,
        detail: cause instanceof Error ? cause.message : String(cause),
        latencyMs: 0,
      };
    } finally {
      checking = false;
    }
  }

  /** 在系统浏览器打开本机 DSH Web（带启动 token）。 */
  function openDsh(): void {
    if (!dshUrl) return;
    void openUrl(dshUrl).catch((cause: unknown) => {
      error = cause instanceof Error ? cause.message : String(cause);
    });
  }

  async function copyPairLink(): Promise<void> {
    try {
      await navigator.clipboard.writeText(pairUrl);
    } catch {
      // 复制失败不打断：二维码仍可扫。
    }
  }

  function formatDate(ms: number): string {
    const date = new Date(ms);
    const pad = (value: number): string => String(value).padStart(2, '0');
    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  }

  // ---- 服务器动作 ----

  async function refreshServer(): Promise<void> {
    try {
      serverStatus = await call<ServerStatus>('server_status');
      if (serverStatus.state === 'online') {
        const devices = await call<ServerDevice[]>('server_device_list');
        serverStatus = { ...serverStatus, devices };
      }
    } catch {
      serverStatus = null;
    }
  }

  // ---- 远程同步（R4：vault/AGENTS/skills 与服务端共享层）----

  let syncStatus = $state<RemoteSyncStatus | null>(null);
  let syncBusy = $state(false);

  async function refreshSync(): Promise<void> {
    try {
      syncStatus = await call<RemoteSyncStatus>('sync_remote_status');
    } catch {
      syncStatus = null;
    }
  }

  async function runSyncNow(): Promise<void> {
    syncBusy = true;
    try {
      syncStatus = await call<RemoteSyncStatus>('sync_remote_now');
    } catch {
      // 保持旧状态展示即可
    } finally {
      syncBusy = false;
    }
  }

  const syncStateText: Record<string, string> = {
    off: '未启用',
    idle: '已同步',
    syncing: '同步中',
    error: '出错',
  };

  function formatDateTime(ms: number | null): string {
    if (!ms) return '—';
    const date = new Date(ms);
    const pad = (value: number): string => String(value).padStart(2, '0');
    return `${formatDate(ms)} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
  }

  async function saveServer(): Promise<void> {
    serverError = '';
    serverSaving = true;
    try {
      await call('server_configure', {
        url: serverUrl,
        instanceId: serverId,
        instanceToken: serverToken,
      });
      await settings.load();
      await refreshServer();
    } catch (cause) {
      serverError = cause instanceof Error ? cause.message : String(cause);
    } finally {
      serverSaving = false;
    }
  }

  async function createServerPair(): Promise<void> {
    serverError = '';
    try {
      serverPair = await call<ServerPairOffer>('server_pair_create');
      await refreshServer();
    } catch (cause) {
      serverError = cause instanceof Error ? cause.message : String(cause);
    }
  }

  async function copyServerPairLink(): Promise<void> {
    if (serverPair) {
      try {
        await navigator.clipboard.writeText(serverPair.pairUrl);
      } catch {
        // 复制失败不打断：二维码仍可扫。
      }
    }
  }

  async function revokeServerDevice(): Promise<void> {
    if (!serverRevokeId) return;
    try {
      await call('server_device_revoke', { deviceId: serverRevokeId });
    } catch (cause) {
      serverError = cause instanceof Error ? cause.message : String(cause);
    } finally {
      serverRevokeId = '';
      serverRevokeName = null;
      await refreshServer();
    }
  }

  const serverStateText: Record<string, string> = {
    off: '未配置',
    connecting: '连接中…',
    online: '已连接',
    backoff: '重连中',
    invalid_config: '配置无效',
  };
  const serverDevices = $derived((serverStatus?.devices ?? []).filter((d) => !d.revoked));
  /** fleet 克制消费：去掉自己后的其它实例（Rust 侧 fleet 快照就绪后自动出现）。 */
  const peers = $derived((serverStatus?.fleet ?? []).filter((p) => !p.selfInstance));

  // ---- 信箱（R5 克制版：投递 + 收件展示；收到即 ack，本地仅展示）----

  let mailOpen = $state(false);
  let mailTo = $state('');
  let mailKind = $state('note');
  let mailText = $state('');
  let mailError = $state('');
  let mailNotice = $state('');
  let mailSending = $state(false);

  /** 服务端支持信箱（welcome.features 带 "mailbox"）且在线时才显示面板。 */
  const mailboxSupported = $derived(
    serverStatus?.state === 'online' && serverStatus.features.includes('mailbox'),
  );
  const mails = $derived(serverStatus?.mailbox ?? []);

  async function sendMail(): Promise<void> {
    mailError = '';
    mailNotice = '';
    if (!mailTo) {
      mailError = '选择目标实例';
      return;
    }
    if (!mailText.trim()) {
      mailError = '写点内容再投递';
      return;
    }
    mailSending = true;
    try {
      await call('mail_send', {
        to: mailTo,
        kind: mailKind.trim() || 'note',
        payload: { text: mailText },
      });
      mailNotice = '已投递';
      mailText = '';
    } catch (cause) {
      mailError = cause instanceof Error ? cause.message : String(cause);
    } finally {
      mailSending = false;
    }
  }

  /** 收件摘要：约定 payload.text 优先，其余 JSON 截断。 */
  function mailPreview(payload: unknown): string {
    if (payload && typeof payload === 'object' && 'text' in (payload as Record<string, unknown>)) {
      const text = String((payload as Record<string, unknown>).text);
      return text.length > 80 ? `${text.slice(0, 80)}…` : text;
    }
    return JSON.stringify(payload).slice(0, 80);
  }
</script>

<svelte:window
  onfocus={() => {
    void refresh();
    void refreshServer();
  }}
/>

<section class="mx-auto w-full max-w-2xl space-y-4">
  <h1 class="qx-page-title">远程</h1>

  <!-- 三分区段控（B3 任务 1）-->
  <div class="flex gap-1" role="tablist" aria-label="远程分区">
    {#each REMOTE_SECTIONS as item (item.id)}
      <button
        role="tab"
        aria-selected={section === item.id}
        class="qx-segment {section === item.id ? 'qx-segment-on' : 'qx-segment-off'}"
        onclick={() => (section = item.id)}
      >
        {item.label}
      </button>
    {/each}
  </div>

  <!-- ============ 配对 ============ -->
  {#if section === 'pair'}
    <section class="qx-card space-y-3 p-4">
      <div class="flex items-center justify-between">
        <h2 class="qx-h">服务器配对</h2>
        <button
          class="qx-btn qx-btn-primary qx-btn-sm"
          disabled={serverStatus?.state !== 'online'}
          onclick={() => void createServerPair()}
        >
          生成配对码
        </button>
      </div>
      {#if serverError}
        <p class="truncate text-xs text-danger" title={serverError}>{serverError}</p>
      {/if}
      {#if serverPair}
        <div class="flex items-center gap-4 rounded-qx-lg border border-line bg-surface p-qx-3">
          <canvas bind:this={serverPairCanvas} class="size-44 shrink-0 rounded bg-white p-1"></canvas>
          <div class="min-w-0 flex-1 space-y-2">
            <p class="font-mono text-lg tracking-widest text-fg">{serverPair.code}</p>
            <p class="break-all font-mono text-qx-xs text-muted">{serverPair.pairUrl}</p>
            {#if serverPairRemaining > 0}
              <p class="text-qx-xs text-muted tabular-nums">
                剩余 {formatCountdown(serverPairRemaining)}
              </p>
            {:else}
              <p class="text-qx-xs text-danger">配对码已过期</p>
            {/if}
            <div class="flex gap-2">
              <button
                class="qx-btn qx-btn-outline qx-btn-sm"
                onclick={() => void copyServerPairLink()}
              >
                复制链接
              </button>
              {#if serverPairRemaining === 0}
                <button
                  class="qx-btn qx-btn-primary qx-btn-sm"
                  onclick={() => void createServerPair()}
                >
                  重新生成
                </button>
              {/if}
              <button class="qx-btn qx-btn-ghost qx-btn-sm" onclick={() => (serverPair = null)}>
                完成
              </button>
            </div>
          </div>
        </div>
      {:else}
        <p class="text-qx-xs text-muted">
          {serverStatus?.state === 'online'
            ? '生成配对码，手机扫码或打开链接输入配对码完成绑定。'
            : '先在「连接状态」分区连接服务器。'}
        </p>
      {/if}
    </section>

    <section class="qx-card space-y-3 p-4">
      <div class="flex items-center justify-between">
        <h2 class="qx-h">局域网配对设备</h2>
        <button class="qx-btn qx-btn-primary qx-btn-sm" onclick={() => (pairDialogOpen = true)}>
          配对新设备
        </button>
      </div>

      {#if pairUrl}
        <div class="flex items-center gap-4 rounded-qx-lg border border-line bg-surface p-qx-3">
          <canvas bind:this={pairCanvas} class="size-44 shrink-0 rounded bg-white p-1"></canvas>
          <div class="min-w-0 flex-1 space-y-2">
            <p class="text-sm text-fg">{pairName}</p>
            <p class="break-all font-mono text-qx-xs text-muted">{pairUrl}</p>
            {#if lanPairRemaining > 0}
              <p class="text-qx-xs text-muted tabular-nums">剩余 {formatCountdown(lanPairRemaining)}</p>
            {:else}
              <p class="text-qx-xs text-danger">配对码已过期</p>
            {/if}
            <div class="flex gap-2">
              <button class="qx-btn qx-btn-outline qx-btn-sm" onclick={() => void copyPairLink()}>
                复制链接
              </button>
              <button class="qx-btn qx-btn-ghost qx-btn-sm" onclick={closePair}> 完成 </button>
            </div>
          </div>
        </div>
      {/if}

      {#if devices.length === 0}
        <p class="text-qx-xs text-muted">还没有设备</p>
      {:else}
        <ul class="divide-y divide-line/60">
          {#each devices as device (device.id)}
            <li class="flex items-center gap-3 py-2 text-sm">
              <span
                class="min-w-0 flex-1 truncate {device.revoked
                  ? 'text-muted line-through'
                  : 'text-fg'}"
              >
                {device.name}
              </span>
              <span class="shrink-0 text-qx-xs text-muted tabular-nums"
                >{formatDate(device.createdAt)}</span
              >
              {#if device.revoked}
                <span class="qx-badge bg-surface text-muted">已删除</span>
              {:else}
                <button
                  class="shrink-0 rounded px-1.5 py-0.5 text-xs text-danger transition-colors hover:bg-danger/10"
                  onclick={() => (revokeTarget = device)}
                >
                  删除
                </button>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  {/if}

  <!-- ============ 连接状态 ============ -->
  {#if section === 'connect'}
    <section class="qx-card space-y-3 p-4">
      <div class="flex items-center justify-between">
        <h2 class="qx-h">服务器</h2>
        {#if serverStatus}
          <span
            class="qx-badge {serverStatus.state === 'online'
              ? 'bg-accent-soft text-accent'
              : serverStatus.state === 'invalid_config'
                ? 'text-danger'
                : 'bg-surface text-muted'}"
          >
            {serverStateText[serverStatus.state] ?? serverStatus.state}
          </span>
        {/if}
      </div>
      <p class="text-qx-xs leading-5 text-muted">
        主通道：接入千寻服务端后，手机在任意网络都能访问本机——无需 EasyTier 组网。地址形如
        <span class="font-mono">wss://relay.example.com</span> 或
        <span class="font-mono">ws://192.168.1.5:23100</span>。
      </p>
      <label class="block space-y-1 text-sm">
        <span class="text-muted">服务器地址</span>
        <input
          class="qx-input w-full"
          type="text"
          placeholder="wss://relay.example.com"
          bind:value={serverUrl}
          spellcheck="false"
        />
      </label>
      <div class="flex gap-3">
        <label class="min-w-0 flex-1 space-y-1 text-sm">
          <span class="text-muted">实例 ID</span>
          <input class="qx-input w-full" type="text" bind:value={serverId} spellcheck="false" />
        </label>
        <label class="min-w-0 flex-1 space-y-1 text-sm">
          <span class="text-muted">实例凭据</span>
          <input
            class="qx-input w-full font-mono"
            type="password"
            bind:value={serverToken}
            spellcheck="false"
          />
        </label>
      </div>
      <div class="flex items-center gap-2">
        <button
          class="qx-btn qx-btn-primary qx-btn-sm"
          disabled={serverSaving}
          onclick={() => void saveServer()}
        >
          {serverSaving ? '保存中…' : '保存并连接'}
        </button>
        {#if serverError}
          <span class="min-w-0 flex-1 truncate text-qx-xs text-danger" title={serverError}>
            {serverError}
          </span>
        {:else if serverStatus?.detail}
          <span class="min-w-0 flex-1 truncate text-qx-xs text-muted" title={serverStatus.detail}>
            {serverStatus.detail}
          </span>
        {/if}
      </div>

      <!-- fleet 克制消费（R5）：服务端 fleet 快照（Rust 侧就绪后自动出现）。 -->
      {#if serverStatus && serverStatus.state === 'online' && serverStatus.fleet !== undefined}
        <div class="space-y-1">
          <p class="text-qx-xs text-muted">同服务器的其它实例</p>
          {#if peers.length === 0}
            <p class="text-qx-xs text-muted">还没有其它实例注册到该服务器。</p>
          {:else}
            <ul class="divide-y divide-line/60">
              {#each peers as peer (peer.instanceId)}
                <li class="flex items-center gap-3 py-2 text-sm">
                  <span
                    class="qx-badge {peer.online
                      ? 'bg-accent-soft text-accent'
                      : 'bg-surface text-muted'} shrink-0"
                  >
                    {peer.online ? '在线' : '离线'}
                  </span>
                  <span class="min-w-0 flex-1 truncate text-fg">
                    {peer.name}
                    <span class="text-qx-xs text-muted">{peer.instanceId}</span>
                  </span>
                  {#if peer.qianxun}
                    <span class="shrink-0 text-qx-xs text-muted tabular-nums">千寻 {peer.qianxun}</span>
                  {/if}
                  {#if peer.dsh}
                    <span class="shrink-0 text-qx-xs text-muted tabular-nums">DSH {peer.dsh}</span>
                  {/if}
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      {/if}

      {#if serverStatus && serverStatus.state === 'online'}
        <div class="space-y-1">
          <p class="text-qx-xs text-muted">已配对设备（服务器级，所有实例共用）</p>
          {#if serverDevices.length === 0}
            <p class="text-qx-xs text-muted">还没有设备——在「配对」分区生成配对码让手机扫码。</p>
          {:else}
            <ul class="divide-y divide-line/60">
              {#each serverDevices as device (device.id)}
                <li class="flex items-center gap-3 py-2 text-sm">
                  <span class="min-w-0 flex-1 truncate text-fg">{device.name}</span>
                  <span class="shrink-0 text-qx-xs text-muted tabular-nums">
                    {formatDate(device.createdAt * 1000)}
                  </span>
                  <button
                    class="shrink-0 rounded px-1.5 py-0.5 text-xs text-danger transition-colors hover:bg-danger/10"
                    onclick={() => {
                      serverRevokeId = device.id;
                      serverRevokeName = device.name;
                    }}
                  >
                    删除
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      {/if}
    </section>

    {#if easytierAbsent}
      <div class="qx-card p-3 text-qx-xs">
        <p class="font-medium text-fg">未检测到 EasyTier 虚拟网卡</p>
        <p class="mt-1 leading-5 text-muted">
          安装并启动 EasyTier 组网（本机与手机同一虚拟网）后，选择名称含 “EasyTier” 的网卡。
        </p>
      </div>
    {/if}

    <section class="qx-card space-y-3 p-4">
      <div class="flex items-center justify-between">
        <h2 class="qx-h">局域网网关（兜底）</h2>
      </div>
      <p class="text-qx-xs leading-5 text-muted">
        不经服务器的局域网 / EasyTier 直连通道，仅作服务器不可达或同一局域网时的兜底；日常接入请用上方「服务器」卡片。回环
        127.0.0.1 恒可用，启用后才对局域网开放。
      </p>
      <label class="flex items-center justify-between text-sm">
        <span>启用远程访问</span>
        <Switch
          label="启用远程访问"
          checked={settings.current?.remote.enabled ?? false}
          onchange={toggleEnabled}
        />
      </label>
      <label class="flex items-center justify-between gap-4 text-sm">
        <span class="shrink-0">绑定网卡</span>
        <select
          class="qx-select min-w-0 flex-1"
          disabled={!interfaces.length}
          value={bindIp}
          onchange={(event) => setBindIp(event.currentTarget.value)}
        >
          <option value="" disabled hidden>选择网卡…</option>
          {#each interfaces as item (item.ip)}
            <option value={item.ip}>
              {item.easytier ? '⚡ ' : ''}{item.name}（{item.ip}）
            </option>
          {/each}
        </select>
      </label>
      <label class="flex items-center justify-between gap-4 text-sm">
        <span class="shrink-0">端口</span>
        <input
          class="qx-input w-32 py-1 text-right invalid:border-danger"
          type="text"
          inputmode="numeric"
          bind:value={portInput}
          onblur={setPort}
          onkeydown={(event) => {
            if (event.key === 'Enter') setPort();
          }}
        />
      </label>
      {#if !portValid}
        <p class="text-qx-xs text-danger">端口范围 1024–65535</p>
      {/if}
      <div class="flex h-5 items-center gap-2 text-qx-xs">
        {#if error}
          <span class="text-danger">{error}</span>
        {:else if status}
          {#if status.listening}
            <span class="qx-badge bg-accent-soft text-accent tabular-nums">
              监听 {status.listening}
            </span>
          {:else}
            <span class="text-muted">未监听</span>
          {/if}
          <span class="text-muted">DSH {status.dshRunning ? '运行中' : '未运行'}</span>
          <span class="text-muted tabular-nums">设备 {status.activeCount}/{status.deviceCount}</span>
          {#if dshUrl}
            <button
              class="shrink-0 rounded px-1.5 py-0.5 text-muted transition-colors hover:bg-accent-soft hover:text-fg"
              title="在系统浏览器打开 DSH Web 界面（带启动 token）"
              onclick={openDsh}
            >
              打开 DSH Web
            </button>
          {/if}
        {:else}
          <span class="text-muted">状态加载中…</span>
        {/if}
      </div>
    </section>

    <section class="qx-card space-y-3 p-4">
      <h2 class="qx-h">本地服务反代</h2>
      <p class="text-qx-xs leading-5 text-muted">
        在 LAN 上另开一个端口（网关端口 + 2），把整个源代理给本机的一个服务——手机浏览器打开
        <span class="font-mono">http://&lt;电脑IP&gt;:&lt;反代端口&gt;/?_qx_to=127.0.0.1:5173</span>
        即可访问本机 dev server（子资源与 WebSocket 一并代理，vite 热更新可用）。
      </p>
      <label class="flex items-center justify-between text-sm">
        <span>启用本地服务反代</span>
        <Switch
          label="启用本地服务反代"
          checked={settings.current?.remote.proxyEnabled ?? false}
          onchange={toggleProxy}
        />
      </label>
      <label class="flex items-center justify-between gap-4 text-sm">
        <span class="min-w-0">
          允许内网目标
          <span class="block text-qx-xs text-muted"
            >默认仅本机（127.0.0.1 / localhost）；打开后可代理内网 IP 服务</span
          >
        </span>
        <Switch
          label="允许内网目标"
          checked={settings.current?.remote.proxyAllowLan ?? false}
          onchange={toggleProxyAllowLan}
        />
      </label>
      {#if status}
        <div class="flex h-5 items-center gap-2 text-qx-xs">
          {#if status.proxyListening}
            <span class="qx-badge bg-accent-soft text-accent tabular-nums">
              反代 {status.proxyListening}
            </span>
            <span class="text-muted tabular-nums">端口 {status.proxyPort}</span>
          {:else if status.proxyEnabled && status.listening}
            <span class="text-muted">反代随网关绑定后自动监听（端口 {status.proxyPort}）</span>
          {:else if status.proxyEnabled}
            <span class="text-muted">未监听：先启用远程访问并选择网卡</span>
          {:else}
            <span class="text-muted">反代已关闭</span>
          {/if}
        </div>
      {/if}
    </section>

    <section class="qx-card space-y-2 p-4">
      <div class="flex items-center justify-between">
        <h2 class="qx-h">自检</h2>
        <button
          class="qx-btn qx-btn-outline qx-btn-sm"
          disabled={checking}
          onclick={() => void runSelfCheck()}
        >
          {checking ? '检查中…' : '检查网关'}
        </button>
      </div>
      {#if selfCheck}
        <p class="text-qx-xs {selfCheck.ok ? 'text-ok' : 'text-danger'}">
          {selfCheck.ok ? '✓ ' : '✗ '}{selfCheck.detail}
          {#if selfCheck.latencyMs > 0}
            <span class="text-muted tabular-nums"> · {selfCheck.latencyMs} ms</span>
          {/if}
        </p>
      {/if}
    </section>
  {/if}

  <!-- ============ 同步 ============ -->
  {#if section === 'sync'}
    <section class="qx-card space-y-2 p-4">
      <div class="flex items-center gap-2">
        <h2 class="qx-h flex-1">远程同步</h2>
        {#if syncStatus?.state !== 'off'}
          <button
            class="qx-btn qx-btn-ghost qx-btn-sm"
            disabled={syncBusy || syncStatus?.state === 'syncing'}
            onclick={() => void runSyncNow()}
          >
            {syncBusy || syncStatus?.state === 'syncing' ? '同步中…' : '立即同步'}
          </button>
        {/if}
      </div>
      <p class="text-qx-xs text-muted">笔记 / AGENTS.md / skills 与服务端共享层同步。</p>
      {#if syncStatus === null}
        <p class="text-qx-xs text-muted">读取同步状态失败。</p>
      {:else if syncStatus.state === 'off'}
        <p class="text-qx-xs text-muted">
          未启用：配置服务器连接与笔记库后，每 30 秒自动同步一次。
        </p>
      {:else}
        <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-qx-xs text-muted">
          <span
            class="qx-badge {syncStatus.state === 'idle'
              ? 'bg-accent-soft text-accent'
              : syncStatus.state === 'error'
                ? 'text-danger'
                : 'bg-surface text-muted'}"
          >
            {syncStateText[syncStatus.state] ?? syncStatus.state}
          </span>
          <span class="tabular-nums">拉取 {formatDateTime(syncStatus.lastPullAt)}</span>
          <span class="tabular-nums">推送 {formatDateTime(syncStatus.lastPushAt)}</span>
          <span class="tabular-nums">游标 {syncStatus.cursor}</span>
        </div>
        {#if syncStatus.lastReport}
          <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-qx-xs text-muted">
            <span class="tabular-nums">上行 {syncStatus.lastReport.pushed}</span>
            <span class="tabular-nums">下行 {syncStatus.lastReport.pulled}</span>
            {#if syncStatus.lastReport.conflicts > 0}
              <span class="text-warning">冲突 {syncStatus.lastReport.conflicts}</span>
            {/if}
            {#if syncStatus.lastReport.localConflicts > 0}
              <span class="text-warning">本地改动 {syncStatus.lastReport.localConflicts}</span>
            {/if}
            {#if syncStatus.lastReport.skipped > 0}
              <span class="tabular-nums">跳过 {syncStatus.lastReport.skipped}</span>
            {/if}
          </div>
        {/if}
        {#if syncStatus.lastError}
          <p class="truncate text-qx-xs text-danger" title={syncStatus.lastError}>
            {syncStatus.lastError}
          </p>
        {/if}
      {/if}
    </section>

    <!-- 信箱（R5 克制版）：服务端支持 mailbox 且在线才显示。 -->
    {#if mailboxSupported}
      <section class="qx-card space-y-2 p-4">
        <div class="flex items-center gap-2">
          <h2 class="qx-h flex-1">信箱</h2>
          <button class="qx-btn qx-btn-ghost qx-btn-sm" onclick={() => (mailOpen = !mailOpen)}>
            {mailOpen ? '收起' : '写一封'}
          </button>
        </div>
        <p class="text-qx-xs text-muted">投递给其它实例，离线由服务端暂存。</p>
        {#if mailOpen}
          <div class="space-y-2 rounded-qx-lg border border-line bg-surface p-qx-3">
            <div class="flex gap-3">
              <label class="min-w-0 flex-1 space-y-1 text-sm">
                <span class="text-muted">目标实例</span>
                <select class="qx-input w-full" bind:value={mailTo}>
                  <option value="" disabled>选择…</option>
                  {#each peers as peer (peer.instanceId)}
                    <option value={peer.instanceId}>
                      {peer.name}{peer.online ? '' : '（离线）'}
                    </option>
                  {/each}
                </select>
              </label>
              <label class="w-28 shrink-0 space-y-1 text-sm">
                <span class="text-muted">类型</span>
                <input class="qx-input w-full" bind:value={mailKind} spellcheck="false" />
              </label>
            </div>
            <label class="block space-y-1 text-sm">
              <span class="text-muted">内容</span>
              <textarea class="qx-input w-full" rows="3" bind:value={mailText}></textarea>
            </label>
            <div class="flex items-center gap-2">
              <button
                class="qx-btn qx-btn-primary qx-btn-sm"
                disabled={mailSending || !mailTo || !mailText.trim()}
                onclick={() => void sendMail()}
              >
                {mailSending ? '投递中…' : '投递'}
              </button>
              {#if mailError}
                <span class="min-w-0 flex-1 truncate text-qx-xs text-danger" title={mailError}>
                  {mailError}
                </span>
              {:else if mailNotice}
                <span class="text-qx-xs text-accent">{mailNotice}</span>
              {/if}
            </div>
          </div>
        {/if}
        {#if mails.length === 0}
          <p class="text-qx-xs text-muted">还没有收到信。</p>
        {:else}
          <ul class="divide-y divide-line/60">
            {#each mails.slice(0, 20) as mail (mail.id)}
              <li class="py-2">
                <div class="flex items-center gap-2 text-sm">
                  <span class="qx-badge bg-surface text-muted shrink-0">{mail.kind}</span>
                  <span class="min-w-0 flex-1 truncate text-fg">{mailPreview(mail.payload)}</span>
                  <span class="shrink-0 text-qx-xs text-muted tabular-nums">
                    {formatDateTime(mail.createdAt)}
                  </span>
                </div>
                <p class="text-qx-xs text-muted">来自 {mail.from}</p>
              </li>
            {/each}
          </ul>
          {#if mails.length > 20}
            <p class="text-qx-xs text-muted">仅展示最近 20 封（共 {mails.length} 封）。</p>
          {/if}
        {/if}
      </section>
    {:else}
      <section class="qx-card p-4">
        <p class="text-qx-xs text-muted">连接支持信箱的服务器后可用。</p>
      </section>
    {/if}
  {/if}
</section>

<PromptDialog
  open={pairDialogOpen}
  title="配对新设备"
  label="设备名（如：我的手机）"
  placeholder="我的手机"
  confirmLabel="生成二维码"
  onconfirm={(value) => void pair(value)}
  oncancel={() => (pairDialogOpen = false)}
/>
<ConfirmDialog
  open={revokeTarget !== null}
  title="删除设备"
  message="删除后该设备的已登录会话将立即断开，需要重新配对才能再次访问。确定删除「{revokeTarget?.name ??
    ''}」？"
  confirmLabel="删除"
  danger
  onconfirm={() => void confirmRevoke()}
  oncancel={() => (revokeTarget = null)}
/>
<ConfirmDialog
  open={serverRevokeName !== null}
  title="删除服务器设备"
  message="删除后该设备在所有实例上的访问都会断开，需重新配对。确定删除「{serverRevokeName ??
    ''}」？"
  confirmLabel="删除"
  danger
  onconfirm={() => void revokeServerDevice()}
  oncancel={() => {
    serverRevokeId = '';
    serverRevokeName = null;
  }}
/>
