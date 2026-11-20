/**
 * IPC 合同的唯一来源（架构文档 §5）。
 *
 * 规则：
 * - 命令名与 Rust 侧 `#[tauri::command]` 一一对应，由 `contract.test.ts`
 *   解析 Rust 源码比对锁死，不一致即 `pnpm check` 失败；
 * - 前端任何文件禁止绕过本文件直接 `invoke`（编码规范 §7）；
 * - 入参/返回类型必须与 Rust 侧 serde 结构保持字段级一致。
 */

/** 全部 IPC 命令。新增命令时在这里登记，Rust 侧同名实现。 */
export const IPC_COMMANDS = [
  'app_meta',
  'app_restart',
  'app_diagnostics',
  'app_toggle_devtools',
  'system_theme',
  'settings_get',
  'settings_update',
  'backup_export',
  'backup_inspect',
  'backup_restore',
  'harness_environment',
  'harness_status',
  'harness_proxy_url',
  'harness_start',
  'harness_stop',
  'harness_restart',
  'harness_install',
  'harness_install_node',
  'harness_log',
  'harness_recovery_status',
  'harness_recover_known_good',
  'harness_safe_mode_start',
  'disk_home',
  'disk_scan',
  'disk_scan_stream',
  'disk_scan_stop',
  'disk_clean',
  'search_open',
  'search_status',
  'search_files',
  'search_content',
  'search_cancel',
  'search_wait_ready',
  'search_list_drives',
  'search_read_file',
  'search_open_guard',
  'shots_capture',
  'shots_start',
  'shots_window_at',
  'shots_overlay_ready',
  'shots_set_hotkey',
  'shots_clear_hotkey',
  'shots_copy_clipboard',
  'shots_save',
  'shots_pin',
  'shots_close_overlays',
  'shots_open_pin',
  'window_spawn_view',
  'window_open_external',
  'window_work_area',
  'notes_list',
  'notes_read',
  'notes_save',
  'notes_create',
  'notes_delete',
  'notes_init',
  'notes_search',
  'notes_trash_list',
  'notes_restore',
  'notes_purge',
  'notes_save_asset',
  'notes_read_asset',
  'notes_upload_blob',
  'notes_fetch_blob',
  'notes_versions',
  'notes_restore_version',
  'notes_hard_delete',
  'intel_topics',
  'intel_topic_day',
  'intel_articles',
  'intel_digest_status',
  'intel_digest_start',
  'intel_days',
  'intel_refresh',
  'intel_save',
  'intel_unsave',
  'intel_favorites',
  'intel_mark_read',
  'mario_state_read',
  'mario_state_write',
  'mario_state_append',
  'mario_state_list',
  'bridge_deploy',
  'bridge_status',
  'websearch_deploy',
  'websearch_status',
  'playwright_deploy',
  'playwright_status',
  'moli_status',
  'laya_status',
  'laya_start',
  'laya_stop',
  'qwen_status',
  'qwen_start',
  'qwen_stop',
  'plugins_list',
  'superpowers_deploy',
  'superpowers_status',
  'market_installed',
  'market_install',
  'market_remove',
  'market_unpin',
  'market_sync_pinned',
  'remote_interfaces',
  'remote_status',
  'remote_pair',
  'remote_revoke',
  'remote_self_check',
  'server_status',
  'server_configure',
  'server_pair_create',
  'server_device_list',
  'server_device_revoke',
  'mail_send',
  'sync_status',
  'sync_init',
  'sync_pull',
  'sync_push',
  'sync_remote_now',
  'sync_remote_status',
] as const;

export type IpcCommand = (typeof IPC_COMMANDS)[number];

/** 全部事件通道（Rust 侧 emit ↔ 前端 listen）。 */
export const IPC_EVENTS = [
  'harness://event',
  'harness://install-progress',
  'system://theme',
  'window://closed',
  'intel://updated',
  'intel://digest',
  'intel://fetching',
] as const;

/**
 * system://theme 事件负载：OS「应用模式」是否为暗色。
 * WebView2 媒体查询默认恒报 light 不可信，Rust 注册表直读后推送；
 * ThemeChanged（OS 深浅色切换）时实时再推。
 */
export type SystemThemeEvent = boolean;

// ---------------------------------------------------------------------------
// app_meta
// ---------------------------------------------------------------------------

export interface AppMetaResult {
  name: string;
  version: string;
  identifier: string;
  /** 运行平台：'windows' | 'linux' | 'macos'。前端据此决定是否自绘标题栏。 */
  platform: string;
}

/** app_diagnostics：诊断页基础事实（B3 任务 4）。 */
export interface AppDiagnostics {
  name: string;
  version: string;
  identifier: string;
  platform: string;
  /** 构建 commit 短 sha；取不到为 'unknown'。 */
  commit: string;
  dataDir: string;
  logPath: string;
  logTail: string[];
  /** 实例凭据是否已加密落盘（B3 任务 6）。 */
  credentialEncrypted: boolean;
}

/**
 * 工作区（window_work_area）：窗口所在显示器的可用区域，物理像素。
 *
 * Chromium 的 `screen.avail*` 与 Tauri 的 `monitor.work_area()` 都只认整块
 * 屏幕，不知道窗口管理器的保留区（omarchy 左侧 28px 竖条）。Linux 自绘
 * 最大化时以本矩形为准，才不会盖住那根竖条。
 */
export interface WorkArea {
  /** 左上角 X（物理像素）。 */
  x: number;
  /** 左上角 Y（物理像素）。 */
  y: number;
  /** 宽度（物理像素）。 */
  width: number;
  /** 高度（物理像素）。 */
  height: number;
}

// ---------------------------------------------------------------------------
// settings_get / settings_update
// ---------------------------------------------------------------------------

export type ThemePreference = 'system' | 'light' | 'dark';

export interface WindowGeometry {
  x: number;
  y: number;
  width: number;
  height: number;
  maximized: boolean;
}

export interface WindowSettings {
  closeToTray: boolean;
  startMinimized: boolean;
  geometry: WindowGeometry | null;
}

export type DshVersionStrategy = 'pinned' | 'existing';

export type DshHomePolicy = 'isolated' | 'system';

/**
 * DSH 来源：
 * - `bundled`：千寻私有 npm prefix 自装并托管（默认，行为不变）；
 * - `external`：不内置 DSH，直接用用户全局安装的 `dsh` 可执行文件。
 */
export type DshSource = 'bundled' | 'external';

export interface DshSettings {
  port: number;
  allowRandomFallback: boolean;
  versionStrategy: DshVersionStrategy;
  autostart: boolean;
  home: DshHomePolicy;
  /** DSH 来源（bundled = 千寻托管安装；external = 用户全局安装）。 */
  source: DshSource;
}

export interface MirrorsSettings {
  nodeBinary: 'auto' | 'official' | 'npmmirror';
  npmRegistry: string;
}

export interface SearchSettings {
  rootHistory: string[];
}

/** 联网搜索的一个引擎（R001 D2）。 */
export interface WebEngineSettings {
  id: string;
  /** bing / duckduckgo / searxng（baidu 已移除：对无 cookie 抓取硬反爬）。 */
  kind: 'bing' | 'duckduckgo' | 'searxng';
  /** searxng 实例地址（其余类型为空串）。 */
  endpoint: string;
}

/** 联网搜索设置（R001）。 */
export interface WebSettings {
  defaultEngine: string;
  engines: WebEngineSettings[];
  resultLimit: number;
  /**
   * moli 抓取代理（R001-TUN）：空 = 直连；'off' = 显式直连；
   * 其它 = 传给 moli --http-proxy（如 socks5://127.0.0.1:1080）。
   */
  proxy: string;
}

/** Moli 本机管理设置（R001 D8/D10）。 */
export interface MoliSettings {
  enabled: boolean;
  pinnedVersion: string;
  /** 自备二进制绝对路径；空 = 受管安装。 */
  binaryPath: string;
}

/** Laya 决策引擎环境（环境页配置；权重不入 git，docs/09 §5.1）。 */
export interface LayaSettings {
  /** sidecar 可执行文件；空 = 按探测链定位。 */
  serverExe: string;
  /** 模型 bundle 目录（含 laya.onnx）；空 = 探测 exe 同级 models/。 */
  modelDir: string;
  port: number;
  threads: number;
}

/** Laya 侧车状态（laya_status/start/stop 返回）。 */
export interface LayaStatus {
  /** /health 探测通过（含外部启动的实例）。 */
  running: boolean;
  healthCheckpoint: string | null;
  /** 千寻自有子进程 PID；外部实例为 null。 */
  pid: number | null;
  port: number;
  threads: number;
  serverExe: string | null;
  modelDir: string | null;
  detail: string | null;
}

/** Qwen3.8-Flash-Next 本地模型服务（Strata 引擎，OpenAI/Anthropic 兼容）配置。 */
export interface QwenSettings {
  /** Strata 程序本体目录（含 serve\server.py 与 Python 运行时）。 */
  strataHome: string;
  /** 引擎配置：绝对路径，或相对 strataHome 的文件名（规范档在 D:\AI\Strata\strata-iq3_xxs.json）。 */
  config: string;
  port: number;
}

/** Qwen 服务状态。 */
export interface QwenStatus {
  /** 端口有监听者（含外部实例）。 */
  running: boolean;
  /** /health 明确 200（Strata 载入模型期间连接拒绝或非 200）。 */
  ready: boolean;
  pid: number | null;
  port: number;
  /** 生效的引擎配置绝对路径；未配置/程序目录不存在为 null。 */
  configJson: string | null;
  detail: string | null;
}

/** `env://log` 事件负载：Laya/QWen 侧车子进程的一行输出（tools/mod.rs 同名结构）。 */
export interface EnvProcLogLine {
  /** 侧车标识。 */
  tool: 'laya' | 'qwen';
  /** 输出流。 */
  stream: 'stdout' | 'stderr';
  /** 单行文本（已去行尾换行；非 UTF-8 字节按 lossy 转换）。 */
  line: string;
}

/** 工具管理设置（R001）。 */
export interface ToolsSettings {
  moli: MoliSettings;
  laya: LayaSettings;
  qwen: QwenSettings;
}

export interface Settings {
  schemaVersion: number;
  theme: ThemePreference;
  window: WindowSettings;
  dsh: DshSettings;
  mirrors: MirrorsSettings;
  search: SearchSettings;
  /** 联网搜索域（R001）。 */
  web: WebSettings;
  hotkeys: HotkeysSettings;
  notes: NotesSettings;
  remote: RemoteSettings;
  /** 千寻服务端（docs/19）：token 不入备份，server_configure 独占写入。 */
  server: ServerSettings;
  /** 插件清单（08 设计 §2）。 */
  plugins: PluginsSettings;
  /** 工具管理（R001）：Moli 无头浏览器。 */
  tools: ToolsSettings;
}

/**
 * settings_update 的入参：字段级部分更新。
 * schemaVersion 与 window.geometry 由 Rust 侧独占管理，前端不可通过补丁修改。
 */
export interface SettingsPatch {
  theme?: ThemePreference;
  window?: Partial<Pick<WindowSettings, 'closeToTray' | 'startMinimized'>>;
  dsh?: Partial<Omit<DshSettings, never>>;
  mirrors?: Partial<MirrorsSettings>;
  search?: Partial<SearchSettings>;
  web?: Partial<WebSettings>;
  tools?: {
    moli?: Partial<MoliSettings>;
    laya?: Partial<LayaSettings>;
    qwen?: Partial<QwenSettings>;
  };
  hotkeys?: Partial<HotkeysSettings>;
  notes?: Partial<NotesSettings>;
  remote?: Partial<RemoteSettings>;
}

// ---------------------------------------------------------------------------
// intel_*（情报域，docs/17；M3 起所有主题都是杂志流，无榜单形态）
// ---------------------------------------------------------------------------

/** intel_topics 返回项：主题卡片的三行信息。 */
export interface IntelTopicStatus {
  id: string;
  label: string;
  /** 当天条目数（条）。 */
  todayCount: number;
  /** 最近一次成功抓取（毫秒；任一源）。 */
  lastFetchAt: number | null;
  /** 全部源都成功过且无遗留错误。 */
  ok: boolean;
  /** 抓取进行中。 */
  fetching: boolean;
  /** 汇总错误摘要。 */
  lastError: string | null;
  /** 抓取中当前并发请求（状态页「正在请求 xxx」）。 */
  active: SourceActivity[];
}

/** Feed 条目：原始字段永不改写，来源 URL 常驻。 */
export interface FeedItem {
  /** sha2(sourceId + 归一化 url)：同源幂等去重主键。 */
  id: string;
  /** 源标识（徽章显示）。 */
  sourceId: string;
  /** 原文标题，永不改写。 */
  title: string;
  /** 来源 URL。 */
  url: string;
  /** 源自带的原始摘要（无则空串）。 */
  summary: string;
  /** 热度/排名（无热度语义 = null）。 */
  heat: number | null;
  /** 发布时间（毫秒；源未给 = 抓取时刻）。 */
  publishedAt: number | null;
  /** 首次入库时间（毫秒）。 */
  firstSeenAt: number;
}

/** Design Arena / 模型家族条目等榜单类型已在 M3 移除（docs/17 §7.6）。 */

/** intel_topic_day 返回：当天无数据 items 为 null。 */
export interface IntelTopicDay {
  topicId: string;
  date: string;
  items: FeedItem[] | null;
  fetchedAt: number | null;
  /** 已读表（只含本日条目 id）。 */
  read: Record<string, number>;
}

/** intel_save 入参：收藏 = 深拷贝快照。 */
export interface IntelSaveArgs {
  topicId: string;
  feed?: FeedItem | null;
  article?: Article | null;
}

/** 收藏条目。旧数据可能残留 model 字段（榜单时代），读取端忽略。 */
export interface IntelFavorite {
  /** feed.id / article.id。 */
  id: string;
  topicId: string;
  savedAt: number;
  feed: FeedItem | null;
  article: Article | null;
}

/** intel://updated 事件负载。 */
export interface IntelUpdatedEvent {
  topicId: string;
}

// ---------------------------------------------------------------------------
// intel 出刊文章（Agent 编辑部，docs/17 §7.4）
// ---------------------------------------------------------------------------

/** 文章的原始来源引用（多源归并时多条）。 */
export interface ArticleSource {
  /** 原 FeedItem.id。 */
  itemId: string;
  sourceId: string;
  url: string;
  /** 原文标题（永不改写）。 */
  title: string;
}

/** 加工成品文章：Agent 撰写的中文内容。 */
export interface Article {
  id: string;
  topicId: string;
  title: string;
  lead: string;
  body: string[];
  tags: string[];
  /** Agent 评的重要性 1-5。 */
  importance: number;
  sources: ArticleSource[];
  /** 加工模型（provider/model，溯源）。 */
  model: string;
  createdAt: number;
}

/** intel_articles 返回：当天出刊（articles 空 = 尚未出刊）。 */
export interface ArticlesDay {
  topicId: string;
  date: string;
  /** 出刊模型；空串 = 未出刊。 */
  model: string;
  articles: Article[];
}

/** 出刊阶段（intel://digest 的 stage）。 */
export type DigestStage =
  | 'idle'
  | 'fetching'
  | 'triage'
  | 'bodies'
  | 'rewriting'
  | 'synthesis'
  | 'done'
  | 'failed'
  | 'llm-unavailable';

/** intel://digest 事件负载 + intel_digest_status 返回值。 */
export interface DigestProgress {
  topicId: string;
  stage: DigestStage;
  done: number;
  total: number;
  message: string;
  startedAt: number | null;
}

/** 一个正在进行的 HTTP 请求（intel://fetching 事件项）。 */
export interface SourceActivity {
  sourceId: string;
  url: string;
}

/** intel://fetching 事件负载：某主题当前并发中的请求（active 空 = 结束）。 */
export interface IntelFetchingEvent {
  topicId: string;
  active: SourceActivity[];
}

// ---------------------------------------------------------------------------
// backup_*（数据备份域）
// ---------------------------------------------------------------------------

/**
 * backup_export 返回：备份包落盘位置与体量。
 * 备份包含 API Key 明文，UI 需在显著位置提示用户妥善保管。
 */
export interface BackupExportResult {
  path: string;
  sizeBytes: number;
  fileCount: number;
}

/** 备份包顶层 manifest.json（backup_inspect 的返回）。 */
export interface BackupManifest {
  kind: string;
  schemaVersion: number;
  /** 本地时间（展示用）。 */
  createdAt: string;
  /** 导出时的千寻版本。 */
  appVersion: string;
  /** 导出时的 DSH 版本（未安装 = null）。 */
  dshVersion: string | null;
  workspaceCount: number;
  sessionCount: number;
  /** 插件清单条数（旧包读出 0，serde default 兼容）。 */
  pluginCount: number;
  /** 包内数据文件总数（不含 manifest 自身）。 */
  fileCount: number;
}

/** backup_restore 返回：还原统计与回滚包位置（null = 还原前无可备份现状）。 */
export interface BackupRestoreReport {
  restoredFiles: number;
  preRestoreBackup: string | null;
  /** 还原的清单里当前 profile 未落盘的插件个数（>0 时显示「补装插件」）。 */
  pluginsMissing: number;
}

// ---------------------------------------------------------------------------
// harness_*（DSH 托管域）
// ---------------------------------------------------------------------------

/** `node --version` 的三段号（Rust node-runtime::Version）。 */
export interface NodeVersion {
  major: number;
  minor: number;
  patch: number;
}

export type NodeSource = 'path' | 'nvm' | 'fnm' | 'volta' | 'system' | 'managed';

export interface NodeInstallation {
  path: string;
  version: NodeVersion;
  source: NodeSource;
}

export function formatNodeVersion(version: NodeVersion): string {
  return `v${version.major}.${version.minor}.${version.patch}`;
}

export interface HarnessEnvironment {
  node: NodeInstallation | null;
  allNodeRuntimes: NodeInstallation[];
  minimumNode: NodeVersion;
  dshInstalled: boolean;
  dshVersion: string | null;
  /**
   * 已装的 DSH 是否等于千寻要求的版本（ADR-015）。
   * `false` 时启动被拒，必须由用户点「重装」。
   */
  dshVersionMatches: boolean;
  installSpec: string;
  dshEntry: string;
  workspace: string;
  dshHome: string;
  /** 一键安装将下载的 Node 版本（Rust 侧单一事实源，避免前端硬编码）。 */
  bundledNodeVersion: string;
  /**
   * DSH 来源：`bundled`（千寻私有 prefix 托管）或 `external`（用户全局
   * 安装的 `dsh`）。外部模式下 `dshInstalled` / `dshVersion` /
   * `dshVersionMatches` 都按外部 dsh 的事实计算（版本判定用「兼容」
   * 语义：同一发行线即通过）。
   */
  dshSource: DshSource;
  /** 外部模式下命中的全局 dsh 可执行文件路径（内置模式为 null）。 */
  dshExternalPath?: string | null;
}

/** supervisor 状态机（serde tag = "phase"）。 */
export type HarnessStatus =
  | { phase: 'stopped' }
  | { phase: 'starting' }
  | {
      phase: 'ready';
      /** scheme://host:port，去 token 的干净 origin（展示、托盘等用）。 */
      origin: string;
      /**
       * 含 `?token=` 的完整 URL。仅供「在系统浏览器打开」（顶层导航不受
       * SameSite 限制）；DSH 页 iframe 走 `harness_proxy_url` 的回环代理
       * （Strict cookie 在跨站 iframe 不可携带，cookie 由服务端持有）。
       */
      url: string;
      pid: number;
      /**
       * 上游 DSH 是**复用**本机已经在跑的实例（外部模式 + 已有 dsh web），
       * 不是千寻自己拉起的。千寻对它只有使用权：不 kill、不重启它。
       * 共享实例没有启动 token（拿不到），故 `url` 给的是千寻自己的回环
       * 网关地址（cookie 由网关在服务端持有）。
       */
      shared: boolean;
    }
  | { phase: 'restarting'; attempt: number; delayMs: number }
  | { phase: 'failed'; reason: string };

/** harness_proxy_url 返回：DSH 回环代理地址（http://127.0.0.1:<port>）；未启动 = null。 */
export type HarnessProxyUrlResult = string | null;

export type HarnessStream = 'stdout' | 'stderr';

export interface HarnessLogLine {
  stream: HarnessStream;
  line: string;
}

/** harness://event 事件负载（serde tag = "kind"）。 */
export type HarnessEvent =
  ({ kind: 'status' } & HarnessStatus) | { kind: 'log'; stream: HarnessStream; line: string };

export function formatHarnessStatus(status: HarnessStatus): string {
  switch (status.phase) {
    case 'stopped':
      return '未运行';
    case 'starting':
      return '启动中…';
    case 'ready':
      return status.shared
        ? `运行中 · ${status.origin}（复用已在运行的实例）`
        : `运行中 · ${status.origin}`;
    case 'restarting':
      return `重启中（第 ${status.attempt} 次，${status.delayMs}ms 后）`;
    case 'failed':
      return `启动失败：${status.reason}`;
  }
}

/**
 * harness://install-progress 事件负载（serde tag = "stage"）。
 * Node 下载带字节级进度；DSH 走 pnpm，只有包数推进。
 * 可选数值字段为 null 表示该维度暂无数据，展示层沿用上一个事件。
 */
export type InstallProgress =
  | { stage: 'node-manifest'; source: string }
  | {
      stage: 'node-download';
      source: string;
      url: string;
      totalBytes: number | null;
      downloadedBytes: number;
    }
  | { stage: 'node-finalize'; source: string; activity: string }
  | {
      stage: 'dsh-packages';
      registry: string;
      resolved: number | null;
      downloaded: number;
      added: number;
      totalHint: number | null;
    }
  | { stage: 'done' };

// ---------------------------------------------------------------------------
// moli_status（工具管理，R001）
// ---------------------------------------------------------------------------

/** moli 检测来源。 */
export type MoliSource = 'custom' | 'managed' | 'path' | 'none';

/** moli_status 返回（R001 契约）。 */
export interface MoliStatus {
  installed: boolean;
  version: string | null;
  path: string | null;
  source: MoliSource;
}

// ---------------------------------------------------------------------------
// websearch_deploy / websearch_status（内置联网搜索，R001）
// ---------------------------------------------------------------------------

/** websearch 状态：部署事实 + DSH 运行态。 */
export interface WebsearchStatus {
  /** 插件文件已在 profile node_modules 就位。 */
  deployed: boolean;
  /** cordis.patch.yml 已含本包的 web 覆盖行。 */
  patchEntry: boolean;
  pluginDir: string;
  /** DSH 进程当前是否在跑（跑着则需重启才加载）。 */
  dshRunning: boolean;
}

// ---------------------------------------------------------------------------
// playwright_deploy / playwright_status（内置 playwright 工具，MCP 版）
// ---------------------------------------------------------------------------

/** playwright 状态：部署事实 + 浏览器选择 + DSH 运行态。 */
export interface PlaywrightStatus {
  /** vendor 三件套已在 profile node_modules 就位。 */
  deployed: boolean;
  /** cordis.patch.yml 已含 qx-playwright 条目。 */
  patchEntry: boolean;
  /** 当前浏览器选择：moli / msedge / none。 */
  browser: 'moli' | 'msedge' | 'none';
  /** 三件套所在 profile node_modules 目录。 */
  pluginDir: string;
  /** DSH 进程当前是否在跑（跑着则需重启才加载）。 */
  dshRunning: boolean;
}

// ---------------------------------------------------------------------------
// search_*（搜索域，M2）
// ---------------------------------------------------------------------------

export interface SearchOpen {
  root: string;
  generation: number;
  rebuilt: boolean;
}

export interface SearchStatus {
  root: string | null;
  generation: number;
  scanning: boolean;
  watcherReady: boolean;
  files: number;
}

export interface FileHit {
  path: string;
  score: number;
  /** 文件名内的匹配区间（字节偏移，UTF-8 切片高亮）。 */
  offsets: Array<[number, number]>;
  /** 大小（字节）与修改时间（毫秒）——结果表排序列；stat 失败记 0。 */
  size: number;
  mtime: number;
}

export interface FilesPage {
  items: FileHit[];
  totalMatched: number;
  totalFiles: number;
}

/** search_read_file：搜索页预览窗格（B3 任务 2）。content/dataUrl 按 kind 互斥。 */
export interface FilePreview {
  kind: 'text' | 'markdown' | 'image' | 'binary';
  content: string | null;
  dataUrl: string | null;
  size: number;
  mtime: number;
  /** 字节截断（超 256KB）或行截断（超 200 行）。 */
  truncated: boolean;
}

/**
 * 文件名搜索严格度（汇总 §03 「plain/regex 文件名模式降级为打磨项」反转）：
 * - `fuzzy`：默认，neo_frizbee 字符序列打分（容错最强，可能误中）
 * - `substring`：纯包含（大小写不敏感），适合已知子串
 * - `regex`：把整个 query 当 regex 解析，零宽 / 语法错时返回空 results
 */
export type SearchFilesMode = 'fuzzy' | 'substring' | 'regex';

export interface GrepHit {
  path: string;
  lineNumber: number;
  col: number;
  lineContent: string;
  /** 行内匹配区间（字节偏移）。 */
  offsets: Array<[number, number]>;
  contextBefore: string[];
  contextAfter: string[];
}

export interface GrepOptions {
  regex: boolean;
  smartCase: boolean;
  beforeContext: number;
  afterContext: number;
  /** 文件名 glob 过滤（`*.rs` 按文件名；含 `/` 按相对路径）。空 = 不过滤。 */
  glob?: string;
}

export interface GrepPage {
  items: GrepHit[];
  filesSearched: number;
  filesWithMatches: number;
  /** 流式循环下非 0 仅表示「已中断」，前端不再手动翻页。 */
  nextFileOffset: number;
  aborted: boolean;
}

/** search_content 的流式分片（Tauri Channel 推送）。 */
export interface GrepProgress {
  items: GrepHit[];
  filesSearched: number;
  filesWithMatches: number;
}

/** 一个逻辑盘（search_list_drives 返回项，搜索根选择器）。 */
export interface DriveInfo {
  /** 形如 `C:\` 的根路径。 */
  path: string;
  /** fixed | removable | network | cdrom | ramdisk */
  kind: string;
  totalBytes: number;
  freeBytes: number;
}

// ---------------------------------------------------------------------------
// shots_*（截屏域，M3）
// ---------------------------------------------------------------------------

export interface HotkeysSettings {
  /** Tauri 快捷键语法（如 "Alt+A"）；空串 = 不注册。 */
  screenshot: string;
}

export interface FrozenMonitor {
  index: number;
  /** 虚拟屏幕坐标（物理像素）。 */
  x: number;
  y: number;
  width: number;
  height: number;
  /// DPI 缩放（物理→逻辑换算用）。
  scale: number;
  /** 底图 PNG 路径（convertFileSrc 引用）。 */
  image: string;
}

/** shots_window_at 命中：虚拟屏幕物理像素矩形（微信式窗口感知）。 */
export interface WindowHit {
  x: number;
  y: number;
  width: number;
  height: number;
  /** 窗口标题（悬停提示备用）。 */
  title: string;
}

/** window_spawn_view 的入参：分离某页到独立窗口。 */
export interface WindowSpawnViewArgs {
  view: 'dsh';
}

/**
 * window_open_external 的入参：内置浏览器窗打开外链。
 * - `newWindow=false`：复用单例窗 `browser` 换址聚焦（默认点击）；
 * - `newWindow=true`：新开 `browser-{n}` 后台窗，不抢焦点（中键/Shift）。
 * 返回窗口 label。仅放行 http/https；`browser*` label 不在任何 capability，
 * 远程页面零 IPC 权限。
 */
export interface WindowOpenExternalArgs {
  url: string;
  newWindow: boolean;
}

/** window_open_external 返回：窗口 label（`browser` / `browser-{n}`）。 */
export type WindowOpenExternalResult = string;

/** window://closed 事件负载：主窗据此恢复侧栏项。 */
export interface StandaloneClosedEvent {
  label: string;
  view: 'dsh';
}

// ---------------------------------------------------------------------------
// disk_*（磁盘扫描域）
// ---------------------------------------------------------------------------

/** 目录/文件条目。`children` 永远为空——drill 必新发起一次 `disk_scan_stream`，
 * 千寻 UI 不渲染深层缩进。下钻路径一律走流式扫描，避免把整棵子树塞到 IPC。 */
export interface DiskEntry {
  /** 显示名；占位项为「其余 N 项」（占位项 path 为空串、dir=false）。 */
  name: string;
  /** 绝对路径；占位项为空串（不可下钻/清理）。 */
  path: string;
  /** 递归占用（目录）/ 文件大小（文件）。遍历中此值为部分累加。 */
  size: number;
  /** 是否目录（方块可下钻）。 */
  dir: boolean;
  /** 保留字段，UI 端始终视为空。 */
  children: DiskEntry[];
}

/** disk_home 返回：扫描起点（千寻数据根）+ 受管子目录的展示名。 */
export interface DiskHome {
  root: string;
  labels: Record<string, string>;
}

/** 进度帧里的扫描根直接子项（部分占用，边扫边长数据源）。 */
export interface DiskPartialChild {
  name: string;
  /** 绝对路径（扫描中下钻用）。 */
  path: string;
  /** 遍历中 = 已发现文件的字节和；结束后为精确值。 */
  size: number;
  dir: boolean;
}

/** 占用最大的单个文件（扫描结束 TOP，降序）。 */
export interface DiskLargeFile {
  name: string;
  path: string;
  size: number;
}

/** disk_scan_stream 进度帧（固定 ~100ms 一帧；遍历中所有计数都是部分值）。 */
export interface DiskScanProgress {
  type: 'progress';
  /** 正在遍历的根目录。 */
  root: string;
  files: number;
  dirs: number;
  bytes: number;
  /** 权限/系统错误跳过的条目数（不计入大小）。 */
  skipped: number;
  /** 扫描根直接子项的部分占用（降序，≤200）。 */
  topChildren: DiskPartialChild[];
}

/** disk_scan_stream 结束帧（完成或被停止）：完整树快照，整体替换。 */
export interface DiskScanDone {
  type: 'done';
  root: string;
  /** true = 被停止/出错：树是部分结果，数字不完整。 */
  cancelled: boolean;
  files: number;
  dirs: number;
  skipped: number;
  tree: DiskEntry;
  /** 占用最大的文件 TOP（降序，≤10）。 */
  largestFiles: DiskLargeFile[];
}

/** disk_scan_stream 的流式事件（Tauri Channel 推送）。 */
export type DiskScanEvent = DiskScanProgress | DiskScanDone;

// ---------------------------------------------------------------------------
// notes_*（笔记域，M5）
// ---------------------------------------------------------------------------

export interface NoteMeta {
  /** 相对于库目录的路径（正斜杠）。 */
  path: string;
  title: string;
  tags: string[];
  /** 正文首行摘要（跳过标题行，截断 80 字符）。 */
  excerpt: string;
  /** 文件修改时间（毫秒时间戳）。 */
  updated: number;
  size: number;
  /** B4：文件夹路径（frontmatter folder，缺省空串=根）。 */
  folder: string;
  /** B4：置顶（frontmatter pinned: true）。 */
  pinned: boolean;
}

export interface NoteContent {
  meta: NoteMeta;
  body: string;
}

/** notes_search 命中项（title/tags/body 全文检索）。 */
export interface NoteSearchHit {
  path: string;
  title: string;
  tags: string[];
  updated: number;
  /** 命中片段：body 命中取命中处前后约 30 字，否则取正文摘要。 */
  snippet: string;
  /** 命中字段：title / tags / body。 */
  field: string;
}

/**
 * notes_save 返回（R0 乐观并发，Rust serde tag = "outcome"）：
 * - `saved`：正常落盘；
 * - `conflict`：磁盘 mtime 与 expectedUpdated 不符（典型：agent note_write
 *   绕过 IPC 直写），拒绝覆盖——用户编辑内容已完整写入冲突副本 backupPath，
 *   current 为磁盘上的现内容，编辑器应载入并提示用户核对合并。
 */
export type NoteSaveResult =
  | { outcome: 'saved'; meta: NoteMeta }
  | { outcome: 'conflict'; current: NoteContent; backupPath: string };

export interface NotesSettings {
  /** 库目录绝对路径；空串 = 尚未初始化。 */
  vaultDir: string;
}

/** B4：版本快照（服务端 note_versions；createdAt 为 Unix 秒）。 */
export interface NoteVersion {
  rev: number;
  title: string;
  tags: string[];
  folder: string;
  contentHash: string;
  createdAt: number;
  /** 仅单版详情携带（列表不带）；空正文/极端缺失为 null。 */
  content?: string | null;
}

/** notes_versions rev 缺省 → 列表（rev 降序）。 */
export interface NoteVersionList {
  versions: NoteVersion[];
}

/** notes_restore_version 成功响应（恢复=新 rev，随后走 pull 收敛）。 */
export interface NoteRestoreResult {
  rev: number;
  updatedAt: number;
}

// ---------------------------------------------------------------------------
// bridge_*（DSH 插件桥域，M6）
// ---------------------------------------------------------------------------

export interface BridgeStatus {
  /** 插件文件已在 profile node_modules 就位。 */
  deployed: boolean;
  /** cordis.patch.yml 已含 qx-bridge 条目。 */
  patchEntry: boolean;
  /** patch 配置里的 vault 与当前设置一致。 */
  vaultMatch: boolean;
  vaultDir: string;
  pluginDir: string;
  profileDir: string;
  /** DSH 进程当前是否在跑（跑着则需重启才加载桥）。 */
  dshRunning: boolean;
}

/** plugins_list 返回项：cordis.patch.yml 里注册的一个插件。 */
export interface PluginEntry {
  id: string;
  name: string;
  /** 插件文件已在 profile node_modules 就位。 */
  deployed: boolean;
}

// ---------------------------------------------------------------------------
// market_*（插件市场域）。浏览/搜索在前端（webview fetch 走系统代理，
// npmmirror 全端点带 CORS，见 lib/market/）；Rust 只保留变更面。
// ---------------------------------------------------------------------------

/** market_installed 返回项：profile manifest 里的一项。 */
export interface MarketInstalled {
  name: string;
  /** 依赖范围；内核包为空串。 */
  spec: string;
  /** 在 bundles 数组里 = 启动加载。 */
  active: boolean;
  /** node_modules 已落盘。 */
  deployed: boolean;
  builtin: boolean;
}

/** market_sync_pinned 的逐项结果（08 设计 §4.1，前端逐行渲染）。 */
export interface SyncItemResult {
  name: string;
  ok: boolean;
  /** 已落盘且版本一致 → 跳过（幂等，不算失败）。 */
  skipped: boolean;
  /** 成功：版本；跳过：「已是 x.y.z」；失败：错误摘要。 */
  detail: string;
}

/** harness_recovery_status 返回（08 设计 §11.5）。 */
export interface RecoveryStatus {
  /** known-good 快照是否存在（失败态「恢复」按钮的显示条件）。 */
  snapshotAvailable: boolean;
  /** 安全 profile 是否就绪。 */
  safeProfileReady: boolean;
  /** 当前运行的 DSH 是否来自安全 profile。 */
  safeMode: boolean;
}

// ---------------------------------------------------------------------------
// remote_*（远程网关域，R1）
// ---------------------------------------------------------------------------

export interface RemoteDevice {
  id: string;
  name: string;
  token: string;
  createdAt: number;
  revoked: boolean;
}

export interface RemoteSettings {
  enabled: boolean;
  /** 绑定 IP（本机网卡地址；EasyTier 网卡地址即可）。 */
  bindIp: string;
  port: number;
  devices: RemoteDevice[];
  /** 本地服务反代（docs/20）：LAN 上另绑 port+2，手机直达本机回环服务。 */
  proxyEnabled: boolean;
  /** 反代目标放宽到内网（RFC1918/链路本地/ULA）；默认仅回环。 */
  proxyAllowLan: boolean;
}

/** 服务端域设置（docs/19）：单地址 + 实例凭据（token 不入备份）。 */
export interface ServerSettings {
  /** `ws://host:port` 或 `wss://域名`；空 = 未配置。 */
  url: string;
  instanceId: string;
  instanceToken: string;
  /** 凭据密文槽（B3 任务 6，`dpapi:v1:<base64>`）；null = 未加密。
   * settings_get 返回内存态（instanceToken 恒为明文供服务消费）；
   * 磁盘只留本槽。前端「已加密」标识据本字段是否非空判断。 */
  instanceTokenEnc: string | null;
}

// ---------------------------------------------------------------------------
// plugins（插件清单，08 设计 §2）
// ---------------------------------------------------------------------------

/** 清单条目：装成功的 name@version（内核包不入清单）。 */
export interface PinnedPlugin {
  name: string;
  version: string;
}

export interface PluginsSettings {
  pinned: PinnedPlugin[];
}

export interface NetInterface {
  name: string;
  ip: string;
  easytier: boolean;
}

export interface RemoteStatus {
  enabled: boolean;
  bindIp: string;
  port: number;
  /** 监听地址（未监听 = null）。 */
  listening: string | null;
  deviceCount: number;
  activeCount: number;
  dshRunning: boolean;
  /** 本地服务反代（docs/20）：设置态 + 端口（网关端口 + 2）+ 监听态。 */
  proxyEnabled: boolean;
  proxyPort: number;
  proxyListening: string | null;
}

/** remote_self_check 返回：网关健康自检（带真实 token 走 /qx-gate）。 */
export interface SelfCheck {
  ok: boolean;
  detail: string;
  latencyMs: number;
}

// ---------------------------------------------------------------------------
// server_*（千寻服务端，docs/19）
// ---------------------------------------------------------------------------

/** 同服务器的其它实例（fleet 快照条目；Rust OnlineStatus.fleet 条目）。 */
export interface FleetPeer {
  instanceId: string;
  name: string;
  online: boolean;
  /** 实例上报的千寻版本（未上报 = null）。 */
  qianxun: string | null;
  /** 实例上报的 DSH 版本（未上报 = null）。 */
  dsh: string | null;
  /** true = 这是本机自己的实例（列表渲染时过滤）。 */
  selfInstance: boolean;
}

/** 信箱里的一封信（OnlineStatus.mailbox 条目；payload 原样透传）。 */
export interface MailEntry {
  id: string;
  from: string;
  kind: string;
  payload: unknown;
  /** boxed 重投带服务端创建时间；实时 push 为本机接收时间。 */
  createdAt: number;
}

/** server_status 返回：服务端隧道连接状态。 */
export interface ServerStatus {
  /** off / connecting / online / backoff / invalid_config */
  state: string;
  url: string;
  instanceId: string;
  detail: string | null;
  devices: ServerDevice[];
  lastPair: ServerPairOffer | null;
  /** 同服务器实例列表（Rust 侧 fleet 快照就绪后出现；未就绪 = undefined）。 */
  fleet?: FleetPeer[];
  /** 服务端能力位（"fleet"/"mailbox"…；空数组 = 未上线或旧服务端）。 */
  features: string[];
  /** 最近收到的信箱邮件（新在前，上限 100；收到即 ack，本地仅展示）。 */
  mailbox: MailEntry[];
}

/** 服务端级已配对设备（DeviceSnapshot 条目）。 */
export interface ServerDevice {
  id: string;
  name: string;
  createdAt: number;
  lastSeenAt: number;
  revoked: boolean;
}

/** server_pair_create 返回：一次性配对码（5 分钟有效）。 */
export interface ServerPairOffer {
  code: string;
  expiresAt: number;
  /** 手机直接可开的配对页地址。 */
  pairUrl: string;
}

// ---------------------------------------------------------------------------
// sync_*（同步域，S1 第一阶段）
// ---------------------------------------------------------------------------

export interface SyncStatus {
  gitAvailable: boolean;
  initialized: boolean;
  hasRemote: boolean;
  dirty: number;
  ahead: number | null;
  behind: number | null;
  vault: string;
}

// ---------------------------------------------------------------------------
// sync_remote_*（远程同步客户端，R4：vault + dsh-home ↔ /api/sync/*）
// ---------------------------------------------------------------------------

/** 一轮远程同步的结果摘要（sync_remote_status.lastReport）。 */
export interface SyncRemoteReport {
  /** 应用的远端变更数（写入或删除）。 */
  pulled: number;
  /** 推送成功的文件数。 */
  pushed: number;
  /** 推送 409 次数（服务端冲突响应不含内容：基准 rev 推进、本地不动，经下一轮拉取安全网收敛）。 */
  conflicts: number;
  /** 拉取撞上本地未同步修改的次数（远端内容落 remote-conflict- 副本）。 */
  localConflicts: number;
  /** 跳过数（超限/二进制/读取失败/非法路径）。 */
  skipped: number;
  /** 本地已删但远端仍在的条数（首版不推删，仅计数）。 */
  deletedLocal: number;
}

/** sync_remote_status / sync_remote_now 返回：远程同步引擎状态。 */
export interface RemoteSyncStatus {
  /** off（未配置）/ idle（上次成功）/ syncing（进行中）/ error（上次失败）。 */
  state: string;
  lastPullAt: number | null;
  lastPushAt: number | null;
  lastError: string | null;
  cursor: number;
  lastReport: SyncRemoteReport | null;
}

/**
 * 字节偏移区间切分：Rust 侧给的是 UTF-8 字节偏移，这里换算成
 * JS 字符下标供 slice/高亮使用。
 */
export function sliceByByteOffsets(
  text: string,
  offsets: Array<[number, number]>,
): Array<{
  text: string;
  matched: boolean;
}> {
  // 先构建字节→字符映射（仅按需扫描一次）。
  const byteToChar = new Map<number, number>();
  let bytes = 0;
  for (let index = 0; index < text.length; index++) {
    byteToChar.set(bytes, index);
    // surrogate pair 算 2 个 char 但 4 字节；统一按 code point 展开。
    const code = text.codePointAt(index) ?? 0;
    bytes += code <= 0x7f ? 1 : code <= 0x7ff ? 2 : code <= 0xffff ? 3 : 4;
    if (code > 0xffff) index++;
  }
  byteToChar.set(bytes, text.length);

  const segments: Array<{ text: string; matched: boolean }> = [];
  let cursor = 0;
  for (const [start, end] of offsets) {
    const charStart = byteToChar.get(start) ?? text.length;
    const charEnd = byteToChar.get(end) ?? text.length;
    if (charStart > cursor) {
      segments.push({ text: text.slice(cursor, charStart), matched: false });
    }
    if (charEnd > charStart) {
      segments.push({ text: text.slice(charStart, charEnd), matched: true });
    }
    cursor = Math.max(cursor, charEnd);
  }
  if (cursor < text.length) {
    segments.push({ text: text.slice(cursor), matched: false });
  }
  return segments.length > 0 ? segments : [{ text, matched: false }];
}
