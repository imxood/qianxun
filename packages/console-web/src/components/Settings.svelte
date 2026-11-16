<script lang="ts">
  import { api, type SessionInfo } from '../lib/api';
  import { isoDate, relativeTime } from '../lib/fmt';
  import { startPolling } from '../lib/poll';
  import { toast } from '../lib/toast.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';

  /** 设置页（B3）：改口令 + 会话列表 + 踢会话。 */
  const POLL_MS = 3000;

  let currentPassword = $state('');
  let newPassword = $state('');
  let changing = $state(false);

  let sessions = $state<SessionInfo[]>([]);
  let loaded = $state(false);
  let failure = $state('');
  let lastSync = $state(0);
  let kickTarget = $state<SessionInfo | null>(null);
  let kicking = $state(false);

  async function refresh(): Promise<void> {
    try {
      sessions = (await api.sessions()).sessions;
      lastSync = Date.now();
      failure = '';
    } catch (cause) {
      failure = cause instanceof Error ? cause.message : '会话列表读取失败';
    } finally {
      loaded = true;
    }
  }

  $effect(() => startPolling(() => void refresh(), POLL_MS));

  const liveSeconds = $derived(lastSync ? Math.floor((Date.now() - lastSync) / 1000) : 0);

  async function changePassword(): Promise<void> {
    if (changing) return;
    if (newPassword.length < 8) {
      toast('新密码至少 8 位', 'fail');
      return;
    }
    changing = true;
    try {
      await api.changePassword(currentPassword, newPassword);
      currentPassword = '';
      newPassword = '';
      toast('口令已修改，其他会话已退出');
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '修改失败', 'fail');
    } finally {
      changing = false;
    }
  }

  async function confirmKick(): Promise<void> {
    const target = kickTarget;
    if (!target || kicking) return;
    kicking = true;
    try {
      await api.kickSession(target.tokenHash);
      toast('会话已踢出');
      kickTarget = null;
      void refresh();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : '踢出失败', 'fail');
    } finally {
      kicking = false;
    }
  }
</script>

<div class="pagehead">
  <div class="flex items-center gap-3">
    <h1>设置</h1>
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

<div class="grid grid-cols-[360px_1fr] gap-4 max-[900px]:grid-cols-1">
  <div class="card h-fit p-5">
    <h2 class="text-[15px] font-semibold">修改口令</h2>
    <form
      class="mt-4 grid gap-3"
      onsubmit={(e) => {
        e.preventDefault();
        void changePassword();
      }}
    >
      <label class="grid gap-1.5 text-[13px]">
        <span class="text-muted">当前口令</span>
        <input
          class="focus-ring rounded-lg border border-line bg-bg px-3 py-2"
          type="password"
          autocomplete="current-password"
          required
          bind:value={currentPassword}
        />
      </label>
      <label class="grid gap-1.5 text-[13px]">
        <span class="text-muted">新口令（至少 8 位）</span>
        <input
          class="focus-ring rounded-lg border border-line bg-bg px-3 py-2"
          type="password"
          autocomplete="new-password"
          minlength="8"
          required
          bind:value={newPassword}
        />
      </label>
      <div class="cell-sub">修改后其他会话将退出登录。</div>
      <button class="btn btn-primary focus-ring" type="submit" disabled={changing}
        >{changing ? '处理中…' : '修改口令'}</button
      >
    </form>
  </div>

  <div class="card overflow-hidden">
    <div class="border-b border-line px-5 py-4">
      <h2 class="text-[15px] font-semibold">会话</h2>
    </div>
    {#if !loaded}
      <div class="p-8 text-center text-sm text-muted">加载中…</div>
    {:else if sessions.length === 0}
      <div class="px-6 py-14 text-center text-[13px] text-muted">没有活跃会话</div>
    {:else}
      <table>
        <thead>
          <tr>
            <th class="text-left">来源 IP</th>
            <th class="text-left">登录</th>
            <th class="text-left">最后活跃</th>
            <th class="text-left">到期</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each sessions as session (session.tokenHash)}
            <tr>
              <td class="font-mono text-muted">{session.lastIp ?? '—'}</td>
              <td>{relativeTime(session.createdAt)}</td>
              <td>{relativeTime(session.lastSeenAt)}</td>
              <td class="text-muted">{isoDate(session.expiresAt)}</td>
              <td class="text-right">
                {#if session.current}
                  <span class="tag tag-ok">当前</span>
                {:else}
                  <button
                    class="btn btn-danger btn-sm focus-ring"
                    onclick={() => (kickTarget = session)}>踢出</button
                  >
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </div>
</div>

<ConfirmDialog
  open={kickTarget !== null}
  title="踢出会话"
  body={kickTarget
    ? `将踢出来自 ${kickTarget.lastIp ?? '未知来源'} 的会话，对方需重新登录。`
    : ''}
  confirmLabel="踢出"
  busy={kicking}
  onConfirm={() => void confirmKick()}
  onClose={() => (kickTarget = null)}
/>
