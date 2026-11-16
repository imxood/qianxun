<script lang="ts">
  /**
   * 诊断页（B3 任务 4）：版本 + commit、隧道/同步状态、日志尾部、一键复制。
   * 数据全部来自 app_diagnostics 与既有状态命令，不新增采集逻辑。
   */
  import { call } from '../../lib/ipc';
  import type {
    AppDiagnostics,
    RemoteStatus,
    RemoteSyncStatus,
    ServerStatus,
  } from '../../lib/ipc/contract';
  import { copyText } from '../search/locate';
  import { nav } from '../../stores/nav.svelte';
  import { toast } from '../../stores/toast.svelte';

  let diag = $state<AppDiagnostics | null>(null);
  let server = $state<ServerStatus | null>(null);
  let lan = $state<RemoteStatus | null>(null);
  let sync = $state<RemoteSyncStatus | null>(null);
  let error = $state('');
  let loading = $state(false);

  async function refresh(): Promise<void> {
    loading = true;
    error = '';
    try {
      diag = await call<AppDiagnostics>('app_diagnostics');
    } catch (cause) {
      error = cause instanceof Error ? cause.message : String(cause);
      loading = false;
      return;
    }
    // 状态类命令各自降级：任一失败不拖垮整页。
    server = await call<ServerStatus>('server_status').catch(() => null);
    lan = await call<RemoteStatus>('remote_status').catch(() => null);
    sync = await call<RemoteSyncStatus>('sync_remote_status').catch(() => null);
    loading = false;
  }

  // 进入页面即刷新（keep-alive 下每次切回都拿最新状态）。
  $effect(() => {
    if (nav.page === 'diagnostics') void refresh();
  });

  const serverStateText: Record<string, string> = {
    off: '未配置',
    connecting: '连接中…',
    online: '已连接',
    backoff: '重连中',
    invalid_config: '配置无效',
  };
  const syncStateText: Record<string, string> = {
    off: '未启用',
    idle: '已同步',
    syncing: '同步中',
    error: '出错',
  };

  function buildReport(): string {
    if (!diag) return '';
    const lines = [
      `千寻诊断 ${new Date().toISOString()}`,
      `版本 ${diag.version} · commit ${diag.commit}`,
      `平台 ${diag.platform} · 标识 ${diag.identifier}`,
      `数据目录 ${diag.dataDir}`,
      `实例凭据 ${diag.credentialEncrypted ? '已加密（DPAPI）' : '未加密或未配置'}`,
      `服务器隧道 ${server ? (serverStateText[server.state] ?? server.state) : '未知'}${server?.url ? ` · ${server.url}` : ''}${server?.detail ? ` · ${server.detail}` : ''}`,
      `局域网网关 ${lan ? (lan.enabled ? (lan.listening ?? '未监听') : '未启用') : '未知'}${lan ? ` · 设备 ${lan.deviceCount}` : ''}`,
      `同步 ${sync ? (syncStateText[sync.state] ?? sync.state) : '未知'}${sync ? ` · 游标 ${sync.cursor}` : ''}${sync?.lastError ? ` · 最近错误 ${sync.lastError}` : ''}`,
      '',
      `日志尾部（${diag.logTail.length} 行，${diag.logPath}）：`,
      ...diag.logTail,
    ];
    return lines.join('\n');
  }

  async function copyReport(): Promise<void> {
    const ok = await copyText(buildReport());
    if (ok) toast.show('诊断信息已复制');
  }
</script>

<section class="mx-auto max-w-4xl space-y-4" data-testid="diagnostics-page">
  <div class="flex items-center justify-between">
    <h1 class="qx-page-title">诊断</h1>
    <div class="flex gap-2">
      <button class="qx-btn qx-btn-ghost" onclick={() => void refresh()} disabled={loading}>
        {loading ? '刷新中…' : '刷新'}
      </button>
      <button class="qx-btn qx-btn-primary" onclick={() => void copyReport()} disabled={!diag}>
        复制诊断信息
      </button>
    </div>
  </div>

  {#if error}
    <div class="qx-card p-qx-4">
      <p class="text-qx-sm text-danger">诊断信息加载失败：{error}</p>
      <button class="qx-btn qx-btn-ghost mt-qx-2" onclick={() => void refresh()}>重试</button>
    </div>
  {:else if diag}
    <div class="qx-card p-qx-4">
      <h2 class="qx-h">版本</h2>
      <dl class="mt-qx-2 grid grid-cols-[6rem_1fr] gap-y-qx-1 text-qx-sm">
        <dt class="text-muted">版本</dt>
        <dd>{diag.name} {diag.version}</dd>
        <dt class="text-muted">Commit</dt>
        <dd class="font-mono" data-testid="diagnostics-commit">{diag.commit}</dd>
        <dt class="text-muted">平台</dt>
        <dd>{diag.platform} · {diag.identifier}</dd>
        <dt class="text-muted">数据目录</dt>
        <dd class="break-all font-mono">{diag.dataDir}</dd>
        <dt class="text-muted">实例凭据</dt>
        <dd>
          {#if diag.credentialEncrypted}
            <span class="text-ok">已加密（DPAPI）</span>
          {:else}
            <span class="text-muted">未加密或未配置</span>
          {/if}
        </dd>
      </dl>
    </div>

    <div class="qx-card p-qx-4">
      <h2 class="qx-h">连接与同步</h2>
      <dl class="mt-qx-2 grid grid-cols-[6rem_1fr] gap-y-qx-1 text-qx-sm">
        <dt class="text-muted">服务器隧道</dt>
        <dd>
          {#if server}
            {serverStateText[server.state] ?? server.state}
            {#if server.url}<span class="text-muted"> · {server.url}</span>{/if}
            {#if server.detail}<span class="text-muted"> · {server.detail}</span>{/if}
          {:else}
            <span class="text-muted">未知</span>
          {/if}
        </dd>
        <dt class="text-muted">局域网网关</dt>
        <dd>
          {#if lan}
            {#if lan.enabled}
              {lan.listening ?? '未监听'} · 设备 {lan.deviceCount}
            {:else}
              未启用
            {/if}
          {:else}
            <span class="text-muted">未知</span>
          {/if}
        </dd>
        <dt class="text-muted">同步</dt>
        <dd>
          {#if sync}
            {syncStateText[sync.state] ?? sync.state} · 游标 {sync.cursor}
            {#if sync.lastError}<span class="text-danger"> · {sync.lastError}</span>{/if}
          {:else}
            <span class="text-muted">未知</span>
          {/if}
        </dd>
      </dl>
    </div>

    <div class="qx-card p-qx-4">
      <div class="flex items-baseline justify-between">
        <h2 class="qx-h">日志尾部</h2>
        <span class="font-mono text-qx-xs text-muted">{diag.logPath}</span>
      </div>
      {#if diag.logTail.length === 0}
        <p class="mt-qx-2 text-qx-sm text-muted">暂无日志</p>
      {:else}
        <pre
          class="mt-qx-2 max-h-72 overflow-auto rounded-qx-md bg-bg p-qx-3 font-mono text-qx-xs leading-relaxed">{diag.logTail.join('\n')}</pre>
      {/if}
    </div>
  {:else}
    <div class="qx-card p-qx-4">
      <p class="text-qx-sm text-muted">加载中…</p>
    </div>
  {/if}
</section>
