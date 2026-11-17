/** `/console/api/*` 的类型与取数封装。
 *
 * 契约原则（docs/20 §4）：一页一次请求，不一行一个端点——3 秒轮询下 round-trip
 * 数会爆炸。所有失败都落到 ApiError.message，页面直接显示，不再各写一套解析。
 */

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly retryAfter?: number,
    /** 完整错误响应体：409 冲突带服务端当前版本全文（合并 UI 用）。 */
    readonly body?: unknown,
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

/** 会话过期广播：轮询/操作遇 401 时由 request() 发出，App 统一 toast + 回登录页。
 *  login 的 401 是密码错、me 的 401 是首屏未登录、logout 自带退出流程，都不发广播。 */
export const SESSION_EXPIRED_EVENT = 'qx:session-expired';

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, {
    credentials: 'same-origin',
    ...init,
    // 只有 JSON 字符串体才盖 content-type；Blob（图片上传）让 fetch 自带类型。
    headers: typeof init?.body === 'string' ? { 'content-type': 'application/json' } : undefined,
  });
  if (!response.ok) {
    const retryAfter = Number(response.headers.get('retry-after'));
    let message = `请求失败（${response.status}）`;
    let body: unknown;
    try {
      body = await response.json();
      const error = (body as { error?: string }).error;
      if (error) message = error;
    } catch {
      // 非 JSON 错误体（如反代的 502 页面）：保留状态码口径的兜底文案。
    }
    if (
      response.status === 401 &&
      path.startsWith('/console/api/') &&
      !path.startsWith('/console/api/login') &&
      !path.startsWith('/console/api/me') &&
      !path.startsWith('/console/api/logout')
    ) {
      window.dispatchEvent(new Event(SESSION_EXPIRED_EVENT));
    }
    throw new ApiError(
      message,
      response.status,
      Number.isFinite(retryAfter) ? retryAfter : undefined,
      body,
    );
  }
  return (await response.json()) as T;
}

const post = <T>(path: string, body?: unknown) =>
  request<T>(path, { method: 'POST', body: body === undefined ? undefined : JSON.stringify(body) });

export const api = {
  login: (username: string, password: string) =>
    post<{ ok: true; username: string }>('/console/api/login', { username, password }),
  logout: () => post<{ ok: true }>('/console/api/logout'),
  me: () => request<{ ok: true; username: string }>('/console/api/me'),

  devices: () => request<{ devices: Device[] }>('/console/api/devices'),
  issuePair: () =>
    post<{ code: string; expiresAt: number; pairUrl: string }>('/console/api/devices/pair'),
  pairStatus: (code: string) =>
    request<PairState>(`/console/api/devices/pair/status?code=${encodeURIComponent(code)}`),
  revoke: (id: string) => post<{ ok: true }>(`/console/api/devices/${id}/revoke`),
  restore: (id: string) => post<{ ok: true }>(`/console/api/devices/${id}/restore`),
  revokeAll: () => post<{ revoked: number }>('/console/api/devices/revoke-all'),
  rotate: (id: string) => post<RotatedCredential>(`/console/api/devices/${id}/rotate`),

  /** 真·断开实例连接（docs/34 §3）：服务端击杀会话；凭据不吊销，客户端可能自动重连。 */
  disconnectInstance: (id: string) =>
    post<{ ok: true }>(`/console/api/instances/${encodeURIComponent(id)}/disconnect`),
  /** 实例令牌轮换（B3）：ttlDays 缺省不过期；明文只回这一次，旧连接立即被断开。 */
  rotateInstance: (id: string, ttlDays?: number) =>
    post<InstanceRotated>(
      `/console/api/instances/${encodeURIComponent(id)}/rotate`,
      ttlDays === undefined ? {} : { ttlDays },
    ),
  renameDevice: (id: string, name: string) =>
    post<{ ok: true }>(`/console/api/devices/${encodeURIComponent(id)}/rename`, { name }),

  // ---- 设置页（B3）----
  changePassword: (currentPassword: string, newPassword: string) =>
    post<{ ok: true }>('/console/api/password', { currentPassword, newPassword }),
  sessions: () => request<{ sessions: SessionInfo[] }>('/console/api/sessions'),
  kickSession: (tokenHash: string) =>
    request<{ ok: true }>(`/console/api/sessions/${tokenHash}`, { method: 'DELETE' }),

  // ---- 数据页：KV 只读（B3，白名单命名空间）----
  kvList: () => request<{ entries: KvEntry[] }>('/console/api/kv'),
  kvGet: (namespace: string, key: string) =>
    request<KvValue>(
      `/console/api/kv/${encodeURIComponent(namespace)}/${encodeURIComponent(key)}`,
    ),

  /** 版本戳（B3）：/healthz 是纯文本 `ok` / `ok <commit>`，不走 JSON 封装。 */
  healthz: async (): Promise<string> => {
    const response = await fetch('/healthz', { credentials: 'same-origin' });
    return response.text();
  },

  overview: () => request<Overview>('/console/api/overview'),
  audit: (query: AuditQuery) => request<AuditPage>(`/console/api/audit${toQuery(query)}`),
  auditCsvUrl: (query: AuditQuery) => `/console/api/audit.csv${toQuery(query)}`,

  // ---- 笔记（docs/34 §3.1：写走与 PC/手机同一套 CAS）----
  notes: (query: NotesQuery = {}) =>
    request<{ notes: NoteSummary[]; folders: string[] }>(
      `/console/api/notes${toNotesQuery(query)}`,
    ),
  note: (id: string) => request<Note>(`/console/api/notes/${encodeURIComponent(id)}`),
  createNote: (input: NoteDraft) =>
    post<{ id: string; rev: number; updatedAt: number }>('/console/api/notes', input),
  /** CAS 更新；409 时 ApiError.body 是 {error:'conflict', current:Note}（合并 UI 用）。 */
  updateNote: (id: string, input: NoteDraft & { expectedRevision: number }) =>
    request<{ rev: number; updatedAt: number }>(`/console/api/notes/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(input),
    }),
  deleteNote: (id: string) =>
    request<{ ok: true; rev: number; updatedAt: number }>(
      `/console/api/notes/${encodeURIComponent(id)}`,
      { method: 'DELETE' },
    ),
  /** 彻底删除（B4）：真删笔记+版本快照+孤儿 blob，不可恢复。 */
  hardDeleteNote: (id: string) =>
    request<{ ok: true }>(`/console/api/notes/${encodeURIComponent(id)}?hard=1`, {
      method: 'DELETE',
    }),
  restoreNote: (id: string) =>
    post<{ ok: true; rev: number; updatedAt: number }>(
      `/console/api/notes/${encodeURIComponent(id)}/restore`,
      {},
    ),
  /** 版本快照列表（B4）：rev 降序，不带正文。 */
  noteVersions: (id: string) =>
    request<{ versions: NoteVersion[] }>(
      `/console/api/notes/${encodeURIComponent(id)}/versions`,
    ),
  /** 单版全文（版本对照用）。 */
  noteVersion: (id: string, rev: number) =>
    request<NoteVersionFull>(
      `/console/api/notes/${encodeURIComponent(id)}/versions/${rev}`,
    ),
  /** 恢复某版 = 该版内容作为新一次 put（rev+1）；409 同 updateNote（合并 UI）。 */
  restoreVersion: (id: string, rev: number, expectedRevision?: number) =>
    post<{ ok: true; rev: number; updatedAt: number }>(
      `/console/api/notes/${encodeURIComponent(id)}/versions/${rev}/restore`,
      expectedRevision === undefined ? {} : { expectedRevision },
    ),
  /** 图片上传：raw bytes（服务端魔数校验 + sha256 去重）。 */
  uploadBlob: (file: Blob) =>
    request<BlobUpload>('/console/api/blobs', { method: 'POST', body: file }),
};

function toNotesQuery(query: NotesQuery): string {
  const params = new URLSearchParams();
  if (query.q) params.set('q', query.q);
  if (query.tag) params.set('tag', query.tag);
  if (query.folder) params.set('folder', query.folder);
  if (query.includeDeleted) params.set('includeDeleted', '1');
  const text = params.toString();
  return text ? `?${text}` : '';
}

function toQuery(query: AuditQuery): string {
  const params = new URLSearchParams();
  if (query.type) params.set('type', query.type);
  if (query.instance) params.set('instance', query.instance);
  if (query.from) params.set('from', String(query.from));
  if (query.until) params.set('until', String(query.until));
  if (query.cursor) params.set('cursor', query.cursor);
  const text = params.toString();
  return text ? `?${text}` : '';
}

// ---- 服务端返回形状（camelCase，与 docs/19 控制面一致） ----

export interface DeviceSession {
  instanceId: string;
  instanceName: string;
  class: 'interactive' | 'page' | 'bulk';
  seconds: number;
  bytesPerSec: number;
}

export interface DeviceCredential {
  hint: string;
  issuedAt: number | null;
  expiresAt: number | null;
}

/** 轮换后的凭据：`token` 明文只在这一条响应里出现，之后再也取不回。 */
export interface RotatedCredential {
  token: string;
  hint: string;
  issuedAt: number;
  expiresAt: number;
}

export interface Device {
  id: string;
  name: string;
  createdAt: number;
  lastSeenAt: number;
  revoked: boolean;
  lastIp: string | null;
  /** 24h 流量（字节）；全页唯一的设备级流量数字。 */
  bytes24h: number;
  /** 占配额比 0..1（该设备流量 / 全站 24h 流量）。 */
  share: number;
  /** 24h 交互/页面两类的占比形状，供 sparkline 用。 */
  shape: number[];
  sessions: DeviceSession[];
  credential: DeviceCredential;
}

export type PairStatus = 'pending' | 'used' | 'expired';

export interface PairState {
  status: PairStatus;
  /** 已兑换时给出设备名（状态机终态，docs/20 §4.4）。 */
  deviceName: string | null;
  expiresAt: number;
}

export interface Kpi {
  instancesOnline: number;
  instancesTotal: number;
  instancesOfflineFor: number | null;
  activeDevices: number;
  bytes24h: number;
  throttled24h: number;
  interactiveThrottled24h: number;
}

export interface Waterline {
  interactive: { level: number; cap: number };
  page: { level: number; cap: number };
  bulk: { level: number; cap: number };
  bandwidth: { level: number; cap: number };
}

export interface OverviewInstance {
  id: string;
  name: string;
  online: boolean;
  version: string | null;
  connectedFor: number | null;
  devices: string[];
  bytes1h: number;
  status: 'ok' | 'limited' | 'offline';
  /** 实例令牌到期时间（B3）；null = 不过期。 */
  expiresAt: number | null;
  /** 24h 上线次数（重连告警数据源）。 */
  reconnects24h: number;
  /** 离线时长（秒）；在线为 null。 */
  offlineFor: number | null;
}

export interface ServerInfo {
  version: string;
  commit: string;
}

/** 概览告警位（B3）：全部来自现有事实，kind 决定文案与动作。 */
export interface Alert {
  kind: 'instance-offline' | 'token-expired' | 'token-expiring' | 'reconnects' | 'cert-expiring';
  instanceId?: string;
  name?: string;
  seconds?: number;
  expiresAt?: number;
  daysLeft?: number;
  count?: number;
}

export interface Overview {
  server: ServerInfo;
  kpi: Kpi;
  waterline: Waterline;
  instances: OverviewInstance[];
  alerts: Alert[];
  /** 24 个小时桶，每桶一类交互字节 + 页面/批量字节。 */
  traffic: { interactive: number[]; other: number[] };
  generatedAt: number;
}

/** 实例轮换响应：明文只回这一次；expiresAt null = 不过期。 */
export interface InstanceRotated {
  token: string;
  expiresAt: number | null;
}

export interface SessionInfo {
  tokenHash: string;
  createdAt: number;
  expiresAt: number;
  lastSeenAt: number;
  lastIp: string | null;
  current: boolean;
}

export interface KvEntry {
  namespace: string;
  key: string;
  rev: number;
  updatedBy: string;
  updatedAt: number;
  size: number;
}

export interface KvValue {
  namespace: string;
  key: string;
  rev: number;
  deleted: boolean;
  updatedBy: string;
  updatedAt: number;
  value: unknown;
}

export interface AuditEvent {
  id: number;
  at: number;
  event: string;
  instanceId: string | null;
  deviceId: string | null;
  detail: Record<string, unknown>;
}

export interface AuditPage {
  events: AuditEvent[];
  nextCursor: string | null;
}

export interface AuditQuery {
  type?: string;
  instance?: string;
  from?: number;
  until?: number;
  cursor?: string;
}

// ---- 笔记（camelCase，与 web.rs note_json / console 列表契约一致） ----

export interface NotesQuery {
  q?: string;
  tag?: string;
  /** 文件夹前缀过滤（含子文件夹，B4）。 */
  folder?: string;
  includeDeleted?: boolean;
}

/** 列表行：不带正文。tags 服务端已归一为数组（B1 契约）。 */
export interface NoteSummary {
  id: string;
  rev: number;
  deleted: boolean;
  title: string;
  tags: string[];
  /** 文件夹路径（''=根，B4 契约1）。 */
  folder: string;
  pinned: boolean;
  mtimeMs: number;
  size: number;
  updatedAt: number;
}

/** 单篇：含正文（非 UTF-8 历史数据为 null）。 */
export interface Note extends NoteSummary {
  content: string | null;
  contentHash: string;
  updatedBy: string;
}

export interface NoteDraft {
  title: string;
  tags: string[];
  folder?: string;
  pinned?: boolean;
  body: string;
}

/** 版本快照列表项（B4）：无正文；createdAt 为 Unix 秒。 */
export interface NoteVersion {
  rev: number;
  title: string;
  tags: string[];
  folder: string;
  contentHash: string;
  createdAt: number;
}

/** 单版全文（对照用）：content 非 UTF-8/缺失为 null。 */
export interface NoteVersionFull extends NoteVersion {
  content: string | null;
}

/** 409 冲突体：current 是服务端当前版本全文，供左右对照合并。 */
export interface NoteConflictBody {
  error: 'conflict';
  current: Note | null;
}

export interface BlobUpload {
  sha256: string;
  size: number;
  mime: string;
  url: string;
}
