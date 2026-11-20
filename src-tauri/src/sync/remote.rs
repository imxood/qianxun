//! 远程同步客户端（R4）：vault 笔记 + dsh-home（AGENTS.md / skills/**）↔
//! 服务端 `/api/sync/*`（.local/plan/README.md 定稿契约）。
//!
//! 通道与鉴权：PC 以实例凭据走 HTTP——`Authorization: Bearer <instance_token>`，
//! 地址复用 settings.server.url（ws→http / wss→https，语义与在线隧道同源）。
//!
//! 契约（对齐 qx-server web.rs/db.rs 实测实现；字段解析保持容错）：
//! - `GET  /api/sync/changes?cursor=<n>` →
//!   `{changes:[{cursor,kind,id|namespace+key,rev,deleted,updatedAt,title?,tags?,
//!     mtimeMs?,size,contentHash,content}],cursor}`
//!   （kind = `note` | `kv`；note 行带 `id`、kv 行带 `namespace`+`key`；
//!   note 用 content 存正文，kv 的 content 是 JSON 字符串文本——服务端把
//!   value 按任意 JSON 序列化存储，客户端解码一层 JSON 引号）
//! - `PUT  /api/notes/{id}`   `{baseRev,title,tags,body}` →
//!   `200 {rev}` | `409 {error:"conflict",current:{rev,updatedAt,contentHash}}`
//! - `PUT  /api/kv/{ns}/{key}` `{baseRev,value}` → 同上（ns = `dsh-home` | `skills`；
//!   value 传 JSON 字符串，服务端序列化存储，与 changes 回读对称）
//!
//! 409 语义：服务端冲突响应**不含内容**——基准 rev 推进到服务端当前值，
//! 本地文件不动（提交内容就是本地文件本身）；下一轮 pull 拉到远端内容时
//! 按「本地 dirty」安全网走（远端落 remote-conflict 副本、本地保留），
//! 随后以新 baseRev 覆盖服务端收敛。
//!
//! 白名单拒默认（定稿）：笔记库全部 `*.md`（排除隐藏文件与 `.trash`）+
//! dsh-home 仅 `AGENTS.md` 与 `skills/**`（再排除隐藏文件、node_modules/
//! target/dist 等），其余一律不上传；单文件 ≤256KB 内联，超限或二进制跳过。
//!
//! 引擎形态：30s 周期全量扫描（内容 sha256 指纹判变更）——lost-event 安全、
//! 天然 debounce、零新增依赖；inotify 精细 watcher 留待后续。
//!
//! 冲突安全网（拉取侧，绝不丢数据）：拉取遇本地未同步修改（内容指纹与
//! 上次同步不符）时，远端内容写 `<stem>.remote-conflict-<ts>.md` 副本，
//! 本地文件保留，下一轮推送以新 baseRev 覆盖服务端（后写者赢，两端
//! 内容都留有副本）。远端 deleted 的本地安全网：文件先备份进 vault
//! `.trash/` 再删除。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::notes::commands::{compose_frontmatter_full, parse_frontmatter_full, strip_frontmatter};

/// 单文件内联上限（与服务端 SYNC_INLINE_MAX 同值：≤ 此值正文随 changes 行
/// 内联；超过走 blob 通道）。
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// blob 通道单文件上限（服务端请求体上限 16MiB 内）。
const MAX_BLOB_BYTES: u64 = 16 * 1024 * 1024;
/// 扫描周期（天然 debounce；inotify 精细 watcher 留待后续）。
const SCAN_INTERVAL: Duration = Duration::from_secs(30);
/// 单请求超时。pub(crate)：notes::remote_api 复用。
pub(crate) const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
/// 远端删除的本地备份目录（vault 内，notes 清单自动跳过 `.` 开头目录）。
const TRASH_DIR: &str = ".trash";
/// 同步游标与指纹的持久化文件（vault 内隐藏文件，不进白名单）。
const STATE_FILE: &str = ".qianxun-sync.json";
/// 递归扫描深度上限。
const MAX_DEPTH: usize = 8;

// ---------------------------------------------------------------------------
// 配置与状态
// ---------------------------------------------------------------------------

/// 一次同步的输入（纯数据，不依赖 tauri——测试直接构造）。
/// 字段 pub(crate)：notes::remote_api（版本历史/硬删/图片 blob）复用同一配置派生。
#[derive(Debug, Clone)]
pub struct SyncConfig {
    /// `http(s)://host[:port]`（由 settings.server.url 翻译）。
    pub(crate) api_base: String,
    pub(crate) instance_token: String,
    pub(crate) vault: PathBuf,
    pub(crate) dsh_home: PathBuf,
}

impl SyncConfig {
    /// 从设置派生；server 三元组或笔记库不齐 → None（引擎置 off）。
    pub fn from_settings(settings: &crate::settings::Settings, dsh_home: PathBuf) -> Option<Self> {
        let server = &settings.server;
        let url = server.url.trim();
        if !url.starts_with("ws://") && !url.starts_with("wss://") {
            return None;
        }
        let authority = url.split("://").nth(1).unwrap_or_default();
        if authority.split('/').next().unwrap_or_default().is_empty() {
            return None;
        }
        if server.instance_id.trim().is_empty() || server.instance_token.trim().is_empty() {
            return None;
        }
        let vault_dir = settings.notes.vault_dir.trim();
        if vault_dir.is_empty() {
            return None;
        }
        let vault = PathBuf::from(vault_dir);
        if !vault.is_dir() {
            return None;
        }
        let api_base = if let Some(rest) = url.strip_prefix("wss://") {
            format!("https://{rest}")
        } else {
            url.replacen("ws://", "http://", 1)
        };
        Some(Self {
            api_base: api_base.trim_end_matches('/').to_owned(),
            instance_token: server.instance_token.clone(),
            vault,
            dsh_home,
        })
    }
}

/// 本地持久化的同步状态（vault/.qianxun-sync.json）。
/// pub(crate)：notes::remote_api 读 revs/note_names 定位服务端 id、硬删后清理。
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub(crate) struct SyncState {
    /// 服务端 change_log 游标（增量拉取起点）。
    pub(crate) cursor: u64,
    /// 已知服务端 rev（按同步 id）——PUT 的 baseRev。
    pub(crate) revs: BTreeMap<String, u64>,
    /// 上次同步确认的内容指纹 sha256（按同步 id）——dirty 判定基准。
    pub(crate) fingerprints: BTreeMap<String, String>,
    /// 服务端随机 id（无 .md 后缀，如 flutter 端笔记）→ 本地文件名（含 .md）。
    /// 同步 id 恒为服务端原始 id（revs/fingerprints/URL 都用它），映射只决定
    /// 落盘文件名；首次拉取生成、此后复用（幂等），title 碰撞追加序号消歧。
    #[serde(default)]
    pub(crate) note_names: BTreeMap<String, String>,
}

/// 一次同步的结果摘要（IPC 可见）。
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    /// 应用的远端变更数（写入或删除）。
    pub pulled: u32,
    /// 推送成功的文件数。
    pub pushed: u32,
    /// 推送 409 次数（服务端冲突响应不含内容：基准 rev 推进、本地不动，
    /// 经下一轮「拉取 dirty 安全网 + 新 baseRev 覆盖」收敛）。
    pub conflicts: u32,
    /// 拉取撞上本地未同步修改的次数（远端内容落 `remote-conflict-` 副本，
    /// 本地保留，下一轮推送覆盖服务端）。
    pub local_conflicts: u32,
    /// 跳过数（超限/二进制/读取失败/非法路径）。
    pub skipped: u32,
    /// 本地已删但远端仍在的条数（首版不推删，仅计数暴露）。
    pub deleted_local: u32,
}

/// 引擎状态（IPC sync_remote_status 返回）。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSyncStatus {
    /// off（未配置）/ idle（上次成功）/ syncing（进行中）/ error（上次失败）。
    pub state: String,
    pub last_pull_at: Option<i64>,
    pub last_push_at: Option<i64>,
    pub last_error: Option<String>,
    pub cursor: u64,
    pub last_report: Option<SyncReport>,
}

impl RemoteSyncStatus {
    fn off() -> Self {
        Self {
            state: "off".into(),
            last_pull_at: None,
            last_push_at: None,
            last_error: None,
            cursor: 0,
            last_report: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 引擎全局（单实例：同一时刻至多一个同步在跑）
// ---------------------------------------------------------------------------

static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Engine {
    status: Option<RemoteSyncStatus>,
}

fn engine() -> &'static Mutex<Engine> {
    ENGINE.get_or_init(|| Mutex::new(Engine::default()))
}

/// 当前引擎状态（未配置/从未跑过 = off）。
pub fn status() -> RemoteSyncStatus {
    engine()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .status
        .clone()
        .unwrap_or_else(RemoteSyncStatus::off)
}

fn set_status(update: impl FnOnce(&mut RemoteSyncStatus)) {
    let mut guard = engine()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let status = guard.status.get_or_insert_with(RemoteSyncStatus::off);
    update(status);
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// 服务循环与 IPC
// ---------------------------------------------------------------------------

/// 常驻服务：周期扫描（配置不齐自动置 off）。由 lib.rs setup spawn。
pub async fn service(app: tauri::AppHandle) {
    loop {
        tick(&app).await;
        tokio::time::sleep(SCAN_INTERVAL).await;
    }
}

/// 一个扫描节拍：读设置 → 配置齐则跑一轮同步 → 状态落引擎。
async fn tick(app: &tauri::AppHandle) {
    let settings = match crate::settings_snapshot(app) {
        Ok(settings) => settings,
        Err(cause) => {
            set_status(|s| {
                s.state = "error".into();
                s.last_error = Some(format!("设置读取失败：{cause}"));
            });
            return;
        }
    };
    let dsh_home = crate::harness::dsh_home(app, &settings);
    let Some(cfg) = SyncConfig::from_settings(&settings, dsh_home) else {
        set_status(|s| {
            if s.state != "off" {
                s.state = "off".into();
            }
        });
        return;
    };
    match run_once(&cfg).await {
        Ok(report) => {
            let cursor = load_state(&cfg).cursor;
            set_status(|s| {
                s.state = "idle".into();
                s.last_error = None;
                s.last_pull_at = Some(now_ms());
                s.last_push_at = Some(now_ms());
                s.cursor = cursor;
                s.last_report = Some(report);
            });
        }
        Err(cause) => {
            // 忙（上一轮还在跑）不算错误：保留原状态，不被「进行中」覆盖。
            if cause.to_string().contains(BUSY_MSG) {
                return;
            }
            set_status(|s| {
                s.state = "error".into();
                s.last_error = Some(cause.to_string());
            });
        }
    }
}

/// 手动触发一轮同步（IPC）：完成（或失败）后返回最新状态。
#[tauri::command]
pub async fn sync_remote_now(app: tauri::AppHandle) -> Result<RemoteSyncStatus> {
    tick(&app).await;
    Ok(status())
}

/// 查询同步状态（IPC，只读）。
#[tauri::command]
pub fn sync_remote_status() -> RemoteSyncStatus {
    status()
}

// ---------------------------------------------------------------------------
// 同步主流程
// ---------------------------------------------------------------------------

/// BUSY 抢占失败的哨兵消息（tick 识别为「忙」而非错误，不覆盖既有状态）。
const BUSY_MSG: &str = "上一轮同步仍在进行中";

/// 一轮完整同步：先拉（远端变更落地，减少无谓冲突）后推（CAS 上传变更）。
pub async fn run_once(cfg: &SyncConfig) -> Result<SyncReport> {
    if BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(Error::Sync(BUSY_MSG.into()));
    }
    let result = run_inner(cfg).await;
    BUSY.store(false, Ordering::SeqCst);
    result
}

async fn run_inner(cfg: &SyncConfig) -> Result<SyncReport> {
    let mut state = load_state(cfg);
    migrate_legacy_note_files(cfg, &mut state);
    let mut report = SyncReport::default();
    let mut errors: Vec<String> = Vec::new();

    // ---- 拉：增量应用远端变更 ----
    if let Err(cause) = pull(cfg, &mut state, &mut report).await {
        errors.push(format!("拉取失败：{cause}"));
    }

    // ---- 推：白名单扫描 + sha256 变更检测 + baseRev CAS ----
    let entries = collect_entries(cfg, &mut report.skipped);
    // 本地删除检测按「同步 id」口径（映射后的原 id）对齐 fp 记账键。
    let live: std::collections::BTreeSet<String> = entries
        .iter()
        .map(|entry| sync_id_for(&state, entry.kind, &entry.id))
        .collect();
    // 本地删除检测：上次已同步、现在白名单里没有了（首版不推删，仅计数）。
    report.deleted_local = state
        .fingerprints
        .keys()
        .filter(|id| !live.contains(*id))
        .count() as u32;
    for entry in &entries {
        let Ok(bytes) = std::fs::read(&entry.path) else {
            report.skipped += 1;
            continue;
        };
        // 只同步文本：非 UTF-8（含 NUL 的二进制）一律跳过。
        let Ok(text) = std::str::from_utf8(&bytes) else {
            report.skipped += 1;
            continue;
        };
        if bytes.len() as u64 > MAX_BLOB_BYTES {
            report.skipped += 1;
            continue;
        }
        let content = text.to_owned();
        let fingerprint = sha_hex(content.as_bytes());
        // note 的同步 id 恒为服务端原始 id：flutter 笔经映射落盘（<title>.md），
        // 文件名反查回原 id；PC 原生笔记（文件名即 id）映射到自身，行为不变。
        // revs/fingerprints 全部按同步 id 记账，fp 短路与 baseRev 才能命中。
        let sync_id = sync_id_for(&state, entry.kind, &entry.id);
        if state
            .fingerprints
            .get(&sync_id)
            .is_some_and(|known| *known == fingerprint)
        {
            continue; // 内容未变
        }
        // 超内联阈值：先直传 blob（服务端按 sha256 校验、幂等），再正常走
        // PUT CAS——服务端把超限正文镜像进 blobs，另一端经 changes 行
        // contentHash→GET blob 取回。
        if bytes.len() as u64 > MAX_FILE_BYTES {
            if let Err(cause) = upload_blob(cfg, &fingerprint, &bytes).await {
                errors.push(format!("blob 上传失败（{}）：{cause}", entry.id));
                report.skipped += 1;
                continue;
            }
        }
        let base_rev = state.revs.get(&sync_id).copied();
        match push_one(cfg, entry, &sync_id, &content, base_rev).await {
            Ok(PushOutcome::Synced { rev }) => {
                state.revs.insert(sync_id.clone(), rev);
                state.fingerprints.insert(sync_id, fingerprint);
                report.pushed += 1;
            }
            Ok(PushOutcome::Conflict { rev }) => {
                // 服务端 409 只回元数据不含内容：基准 rev 推进到服务端当前，
                // 指纹保持不变——本地文件不动（提交内容就是本地文件本身），
                // 无需副本；下一轮 pull 拉到远端内容时按「本地 dirty」安全网
                // 走（远端落 remote-conflict 副本、本地保留），随后以新
                // baseRev 覆盖服务端收敛。rev=0（响应解析失败）不推进，幂等重试。
                if rev > 0 {
                    state.revs.insert(sync_id.clone(), rev);
                }
                report.conflicts += 1;
            }
            Err(cause) => {
                errors.push(format!("推送失败（{}）：{cause}", entry.id));
                report.skipped += 1;
            }
        }
    }

    if save_state(cfg, &state).is_err() {
        errors.push("同步状态写入失败".into());
    }
    if errors.is_empty() {
        Ok(report)
    } else {
        // lastError 有 UI 展示面：只留前 8 条 + 总数（数百文件的错误串可达几十 KB）。
        const MAX_ERROR_LINES: usize = 8;
        let summary = if errors.len() > MAX_ERROR_LINES {
            format!(
                "{}；…等共 {} 条错误",
                errors[..MAX_ERROR_LINES].join("；"),
                errors.len()
            )
        } else {
            errors.join("；")
        };
        Err(Error::Sync(summary))
    }
}

// ---- 拉 ----

#[derive(Deserialize)]
struct ChangesResponse {
    #[serde(default)]
    changes: Vec<RemoteChange>,
    #[serde(default)]
    cursor: u64,
}

#[derive(Deserialize)]
struct RemoteChange {
    /// `note` | `kv`（服务端字段名 `kind`；`table` 留作兼容别名）。
    #[serde(default, alias = "table")]
    kind: String,
    /// note 行的标识（`id`）；kv 行走 `key`（两字段容错兼收）。
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    key: Option<String>,
    /// kv 行的 namespace（服务端 kv 行专用；白名单外不应用）。
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    deleted: bool,
    /// note/kv 统一内容字段（服务端两表都用 `content`；null = 墓碑/超限走 blob）。
    #[serde(default)]
    content: Option<String>,
    /// 旧版兼容别名（kv 曾计划用 value）。
    #[serde(default)]
    value: Option<String>,
    /// 内容指纹：content = null 且非墓碑时经 blob 端点取回（校验此哈希）。
    #[serde(default, rename = "contentHash")]
    content_hash: Option<String>,
    /// note 行的展示标题（服务端独立字段；flutter 端 id 是随机串，文件名
    /// 规范化取它）。
    #[serde(default)]
    title: Option<String>,
    /// note 行的标签。服务端 db.rs `SyncChange.tags` 是 String（存
    /// `serde_json::to_string(tags)` 的 JSON 文本），changes 行原样下发——
    /// 故线上可能是 JSON 字符串 `"[\"a\"]"`，也可能是数组（对端/未来修正）。
    /// 用 Value 容错兼收，经 `remote_tags` 归一成 `Vec<String>`。
    #[serde(default)]
    tags: Option<serde_json::Value>,
    /// B4 契约①：note 行文件夹路径（'' = 库根；缺省按 '' 容错旧服务端）。
    #[serde(default)]
    folder: Option<String>,
    /// B4 契约①：note 行置顶标志（缺省 false）。
    #[serde(default)]
    pinned: Option<bool>,
    /// B4 契约④：硬删墓碑标志（服务端合成最小墓碑 purged=true；正常行与
    /// 软删墓碑恒 false/缺省）。true → 本地真删（含 .trash 备份），不可恢复。
    #[serde(default)]
    purged: bool,
    #[serde(default)]
    rev: u64,
}

impl RemoteChange {
    fn content(&self) -> Option<&str> {
        self.content.as_deref().or(self.value.as_deref())
    }

    /// note 行标签归一（容错服务端字符串形态与数组形态）。
    fn tags(&self) -> Vec<String> {
        remote_tags(self.tags.as_ref())
    }

    /// note 行取 `id`，kv 行取 `key`（服务端 note 行只有 id、kv 行只有 key）。
    fn id(&self) -> &str {
        self.id
            .as_deref()
            .or(self.key.as_deref())
            .unwrap_or_default()
    }

    /// 去重键：kv 行必须带 namespace（裸 key 跨 namespace 会撞——
    /// `settings/AGENTS.md` 与 `dsh-home/AGENTS.md` 是两把不同的钥匙）。
    fn dedup_key(&self) -> String {
        match self.namespace.as_deref() {
            Some(ns) if !ns.is_empty() => {
                format!("{ns}\u{1}{}", self.key.as_deref().unwrap_or_default())
            }
            _ => self.id().to_owned(),
        }
    }
}

async fn pull(cfg: &SyncConfig, state: &mut SyncState, report: &mut SyncReport) -> Result<()> {
    let url = format!("{}/api/sync/changes?cursor={}", cfg.api_base, state.cursor);
    let resp = client()
        .get(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    if !resp.status().is_success() {
        return Err(Error::Sync(format!("HTTP {}", resp.status())));
    }
    let body: ChangesResponse = resp
        .json()
        .await
        .map_err(|cause| Error::Sync(format!("响应解析失败：{cause}")))?;
    // 同一 id 可能拉到多条历史变更（含本端自己刚推、下轮回拉的条目），
    // 只有最高 rev 是当前事实——按 id 去重取最新，避免中间态误判冲突。
    // （服务端按 cursor 升序返回；同键行 rev 与 cursor 同序，rev 最高即末行，
    // 其 deleted 就是键级现状——change_log 行级 deleted 是历史标志，不可逐行扫。）
    let mut latest: BTreeMap<String, RemoteChange> = BTreeMap::new();
    for change in body.changes {
        let id = change.dedup_key();
        match latest.get(&id) {
            Some(existing) if existing.rev >= change.rev => {}
            _ => {
                latest.insert(id, change);
            }
        }
    }
    for (_, change) in latest {
        let kind = match change.kind.as_str() {
            "note" => SyncKind::Note,
            "kv" => SyncKind::Kv,
            _ => {
                report.skipped += 1;
                continue;
            }
        };
        // kv namespace 白名单：客户端只认领 dsh-home/skills 两个命名空间，
        // 其它 ns 的变更没有本地落点——跳过（不能按裸 key 串写到本地）。
        if kind == SyncKind::Kv {
            let ns = change.namespace.as_deref().unwrap_or_default();
            if ns != "dsh-home" && ns != "skills" {
                report.skipped += 1;
                continue;
            }
        }
        let id = change.id().to_owned();
        if id.is_empty() || !valid_rel_id(&id) {
            report.skipped += 1;
            continue;
        }
        // note 文件名规范化：服务端 id 未必带 .md（flutter 端用随机 id、
        // title 独立字段）——落盘统一 <sanitize(title)>.md，映射进
        // SyncState.note_names 保证幂等；同步 id 恒为服务端原始 id。
        let local_rel = if kind == SyncKind::Note && !id.to_lowercase().ends_with(".md") {
            match note_filename(&mut state.note_names, &id, change.title.as_deref()) {
                Some(name) => name,
                None => {
                    report.skipped += 1;
                    continue;
                }
            }
        } else {
            id.clone()
        };
        if change.deleted {
            // B4 契约④：purged=true 是硬删墓碑（服务端真删行后合成）——
            // 本地真删且移除 .trash 同名备份；软删（purged=false）语义不变。
            let hard = kind == SyncKind::Note && change.purged;
            match apply_remote_deletion(cfg, &local_rel, kind, hard) {
                Ok(applied) => {
                    if applied {
                        report.pulled += 1;
                    }
                    state.fingerprints.remove(&id);
                    state.revs.remove(&id);
                }
                Err(_) => report.skipped += 1,
            }
            continue;
        }
        let raw = match change.content().map(str::to_owned) {
            Some(raw) => raw,
            // content = null 且非墓碑：正文超限走 blob——按 contentHash 取回
            // 并校验哈希；取失败（网络/404/哈希不符）整轮报错、cursor 不推进，
            // 下轮重拉（服务端保证 blob 先于 change 行可见，404 仅异常态）。
            None => match change.content_hash.as_deref() {
                Some(sha) if sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) => {
                    fetch_blob(cfg, sha).await?
                }
                _ => {
                    report.skipped += 1;
                    continue;
                }
            },
        };
        // kv 的 content 是服务端 serde_json 序列化后的存储文本（JSON 字符串
        // 带引号）；解码一层拿回原文，非 JSON 字符串（对端发裸文本）原样容错。
        let text = if kind == SyncKind::Kv {
            serde_json::from_str::<String>(&raw).unwrap_or(raw)
        } else {
            // note：服务端 body 是纯 markdown 正文，title/tags/folder/pinned
            // 独立字段——compose 回 frontmatter 再落盘（B4 契约①透传）。
            let stem = file_stem(Path::new(&local_rel));
            note_pull_text(
                change.title.as_deref(),
                &change.tags(),
                change.folder.as_deref().unwrap_or_default(),
                change.pinned.unwrap_or(false),
                &stem,
                &raw,
            )
        };
        let known_fp = state.fingerprints.get(&id).cloned();
        match apply_remote_content(cfg, &local_rel, kind, &text, known_fp.as_deref()) {
            Ok(ApplyOutcome::Unchanged) => {}
            Ok(ApplyOutcome::Applied) => {
                report.pulled += 1;
                state.revs.insert(id.clone(), change.rev);
                state
                    .fingerprints
                    .insert(id.clone(), sha_hex(text.as_bytes()));
            }
            Ok(ApplyOutcome::ConflictLocal) => {
                // 本地有未同步修改：远端内容已落 remote-conflict 副本，
                // 本地保留；基准 rev 推进，下一轮推送覆盖服务端。
                report.local_conflicts += 1;
                state.revs.insert(id.clone(), change.rev);
            }
            Err(_) => report.skipped += 1,
        }
        // B4 契约②：正文 qx-blob 图片引用还原到 vault assets/（引用形式
        // 不变，三端统一）。best-effort：缺 blob 不阻断笔记同步，预览侧按需拉。
        // 用 compose 后的 text：正文原样保留，引用与 raw 一致。
        if kind == SyncKind::Note {
            restore_note_blobs(cfg, &text).await;
        }
    }
    if body.cursor > state.cursor {
        state.cursor = body.cursor;
    }
    Ok(())
}

// ---- 推 ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncKind {
    Note,
    Kv,
}

struct Entry {
    id: String,
    path: PathBuf,
    kind: SyncKind,
    /// kv 的 namespace（dsh-home | skills）；note 为 None。
    ns: Option<&'static str>,
}

enum PushOutcome {
    Synced {
        rev: u64,
    },
    /// 409：服务端只回元数据（current.rev 等），不含内容。
    Conflict {
        rev: u64,
    },
}

async fn push_one(
    cfg: &SyncConfig,
    entry: &Entry,
    sync_id: &str,
    content: &str,
    base_rev: Option<u64>,
) -> Result<PushOutcome> {
    // 服务端 NotePutBody/KvPutBody 的 base_rev 是 i64——serde 拒显式 null（422）；
    // 首推语义 baseRev=0（空键 cur_rev=0，CAS 相等通过）。
    let base = base_rev.unwrap_or_default();
    let (url, payload) = match entry.kind {
        // note：URL 用服务端原始 id（sync_id，flutter 笔为随机串）；title/tags
        // 取自文件 frontmatter（无则 title 回退文件名 stem、tags 空），body 只发
        // 剥去 YAML frontmatter 的 markdown 正文（三端契约：body 不含 frontmatter）。
        SyncKind::Note => {
            let fields = note_push_fields(&entry.id, content);
            (
                format!("{}/api/notes/{}", cfg.api_base, encode_segments(sync_id)),
                serde_json::json!({
                    "baseRev": base,
                    "title": fields.title,
                    "tags": fields.tags,
                    "body": fields.body,
                    "folder": fields.folder,
                    "pinned": fields.pinned,
                }),
            )
        }
        // kv：服务端把 value 当任意 JSON 序列化存储——传 JSON 字符串，
        // changes 回读 content 即同形文本（客户端拉取侧解码一层引号）。
        // key 走单段编码：服务端路由 `/api/kv/{ns}/{key}` 的 key 是单段提取，
        // 多段键（skills/**）斜杠必须转 %2F。
        SyncKind::Kv => {
            let ns = entry.ns.expect("kv 必带 ns");
            (
                format!(
                    "{}/api/kv/{}/{}",
                    cfg.api_base,
                    ns,
                    encode_single_segment(&entry.id)
                ),
                serde_json::json!({ "baseRev": base, "value": content }),
            )
        }
    };
    let resp = client()
        .put(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    let code = resp.status();
    if code.as_u16() == 409 {
        #[derive(Deserialize)]
        struct ConflictBody {
            #[serde(default)]
            current: Option<ConflictCurrent>,
        }
        #[derive(Deserialize)]
        struct ConflictCurrent {
            #[serde(default)]
            rev: u64,
        }
        // 409 body = {error:"conflict", current:{rev,updatedAt,contentHash}}；
        // contentHash 是指纹不是内容——解析失败 rev 记 0（不推进基准，幂等重试）。
        let body: ConflictBody = resp.json().await.unwrap_or(ConflictBody { current: None });
        let rev = body.current.as_ref().map(|c| c.rev).unwrap_or_default();
        return Ok(PushOutcome::Conflict { rev });
    }
    if !code.is_success() {
        return Err(Error::Sync(format!("HTTP {code}")));
    }
    #[derive(Deserialize)]
    struct OkBody {
        #[serde(default)]
        rev: u64,
    }
    let body: OkBody = resp
        .json()
        .await
        .map_err(|cause| Error::Sync(format!("响应解析失败：{cause}")))?;
    Ok(PushOutcome::Synced { rev: body.rev })
}

// ---------------------------------------------------------------------------
// 本地应用（拉取侧）
// ---------------------------------------------------------------------------

enum ApplyOutcome {
    /// 本地与远端一致 / 目标不存在无需动作。
    Unchanged,
    /// 已写入或已删除。
    Applied,
    /// 本地有未同步修改：远端内容落 remote-conflict 副本，本地保留。
    ConflictLocal,
}

/// 应用远端内容：clean（内容与上次同步指纹一致）才直接覆盖；
/// 本地 dirty 时远端内容写 `<stem>.remote-conflict-<ts>.md` 副本、本地保留。
/// `local_rel` 是本地相对落点（note 经 note_names 映射，kv = 同步 id）。
fn apply_remote_content(
    cfg: &SyncConfig,
    local_rel: &str,
    kind: SyncKind,
    text: &str,
    known_fp: Option<&str>,
) -> Result<ApplyOutcome> {
    let path = resolve_local(cfg, local_rel, kind)?;
    let local = std::fs::read_to_string(&path).ok();
    if local.as_deref() == Some(text) {
        return Ok(ApplyOutcome::Unchanged);
    }
    // note 语义去抖：compose 出的 frontmatter 不含本地 created 字段、tags
    // 排版也可能与本地不同——字节不等但 (title,tags,body) 语义一致时视为
    // 未变更，避免回拉自己的推送时误覆盖丢 created / 误判 dirty 生成副本。
    if kind == SyncKind::Note {
        if let Some(local_text) = local.as_deref() {
            if note_semantically_equal(&path, local_text, text) {
                return Ok(ApplyOutcome::Unchanged);
            }
        }
    }
    let local_dirty = match (&local, known_fp) {
        (Some(local_text), Some(fp)) => sha_hex(local_text.as_bytes()) != fp,
        // 本地有文件但从未同步过：保守视为 dirty（远端内容落副本）。
        (Some(_), None) => true,
        _ => false,
    };
    if local_dirty {
        let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
        let stem = file_stem(&path);
        let backup = path.with_file_name(format!("{stem}.remote-conflict-{stamp}.md"));
        crate::atomic::write(&backup, text.as_bytes())
            .map_err(|cause| Error::Sync(format!("远端冲突副本写入失败：{cause}")))?;
        return Ok(ApplyOutcome::ConflictLocal);
    }
    ensure_parent(&path)?;
    crate::atomic::write(&path, text.as_bytes())
        .map_err(|cause| Error::Sync(format!("写入失败：{cause}")))?;
    Ok(ApplyOutcome::Applied)
}

/// 应用远端删除：软删（hard=false）clean 文件先备份进 vault `.trash/` 再删；
/// 硬删（hard=true，B4 契约④ purged 墓碑）真删且移除 `.trash/` 同名备份，
/// 不可恢复。本地 dirty 时软删保留本地（本地赢）；硬删是服务端终态，无条件删。
fn apply_remote_deletion(
    cfg: &SyncConfig,
    local_rel: &str,
    kind: SyncKind,
    hard: bool,
) -> Result<bool> {
    let path = resolve_local(cfg, local_rel, kind)?;
    let existed = path.exists();
    if existed {
        if hard {
            let _ = std::fs::remove_file(&path);
        } else {
            let trash = cfg.vault.join(TRASH_DIR);
            std::fs::create_dir_all(&trash)
                .map_err(|cause| Error::Sync(format!("建回收目录失败：{cause}")))?;
            let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
            let name = entry_name(&path);
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            std::fs::write(trash.join(format!("remote-{stamp}-{name}")), text)
                .map_err(|cause| Error::Sync(format!("删除备份失败：{cause}")))?;
            let _ = std::fs::remove_file(&path);
        }
    }
    // 硬删连 .trash 里的同名备份一起清（本地可能已先软删进回收站）。
    if hard && kind == SyncKind::Note {
        let trash = cfg.vault.join(TRASH_DIR);
        if let Ok(entries) = std::fs::read_dir(&trash) {
            let name = entry_name(&path);
            for entry in entries.flatten() {
                if trash_backup_matches(&entry_name(&entry.path()), &name) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
    Ok(existed)
}

/// `.trash/` 备份名是否对应原文件 `name`：形态 `{14位时间戳}-{name}` 或
/// `remote-{14位时间戳}-{name}`（notes_delete / 远端软删备份同源）。
/// 精确匹配时间戳前缀，避免 `x-a.md` 误配 `-a.md` 后缀。
fn trash_backup_matches(entry: &str, name: &str) -> bool {
    let rest = entry.strip_prefix("remote-").unwrap_or(entry);
    let bytes = rest.as_bytes();
    bytes.len() > 15
        && bytes[..14].iter().all(u8::is_ascii_digit)
        && bytes[14] == b'-'
        && &rest[15..] == name
}

// ---------------------------------------------------------------------------
// 白名单扫描
// ---------------------------------------------------------------------------

/// 白名单条目集合：vault *.md + dsh-home AGENTS.md + skills/**。
/// 超限文件在扫描时即排除并计 skipped；二进制在 push 阶段再校验。
fn collect_entries(cfg: &SyncConfig, skipped: &mut u32) -> Vec<Entry> {
    let mut out = Vec::new();
    // 笔记库：全部 .md（collect 侧排除隐藏目录与 .trash）。
    walk(&cfg.vault, 0, &mut |path| {
        let name = entry_name(path);
        if path.is_dir() {
            return name.starts_with('.');
        }
        if name.starts_with('.') || !name.to_lowercase().ends_with(".md") {
            return false;
        }
        // 冲突安全网副本（-conflict-<时间戳>.md）只留本地，不再同步
        // （它们是快照不是活文档；推出去还会在另一端生成新副本）。
        if name.contains("-conflict-") {
            return false;
        }
        if let Ok(rel) = path.strip_prefix(&cfg.vault) {
            out.push(Entry {
                id: rel.to_string_lossy().replace('\\', "/"),
                path: path.to_path_buf(),
                kind: SyncKind::Note,
                ns: None,
            });
        }
        false
    });
    // dsh-home：AGENTS.md（存在才收）。
    let agents = cfg.dsh_home.join("AGENTS.md");
    if agents.is_file() {
        out.push(Entry {
            id: "AGENTS.md".into(),
            path: agents,
            kind: SyncKind::Kv,
            ns: Some("dsh-home"),
        });
    }
    // dsh-home：skills/**（排除隐藏/node_modules/target/dist 与超限）。
    let skills = cfg.dsh_home.join("skills");
    if skills.is_dir() {
        walk(&skills, 0, &mut |path| {
            let name = entry_name(path);
            if path.is_dir() {
                return name.starts_with('.')
                    || matches!(name.as_str(), "node_modules" | "target" | "dist" | "build");
            }
            if name.starts_with('.') {
                return false;
            }
            if std::fs::metadata(path)
                .map(|meta| meta.len())
                .unwrap_or(u64::MAX)
                > MAX_FILE_BYTES
            {
                *skipped += 1;
                return false;
            }
            if let Ok(rel) = path.strip_prefix(&cfg.dsh_home) {
                out.push(Entry {
                    id: rel.to_string_lossy().replace('\\', "/"),
                    path: path.to_path_buf(),
                    kind: SyncKind::Kv,
                    ns: Some("skills"),
                });
            }
            false
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 浅层遍历辅助：对每个 entry 调 visit；visit(目录) 返回 true = 跳过该目录。
fn walk(dir: &Path, depth: usize, visit: &mut dyn FnMut(&Path) -> bool) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if visit(&path) {
            continue;
        }
        if path.is_dir() {
            walk(&path, depth + 1, visit);
        }
    }
}

// ---------------------------------------------------------------------------
// 工具
// ---------------------------------------------------------------------------

pub(crate) fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

// ---- blob 通道（>256KiB 正文与笔记图片，`/api/sync/blobs/{sha256}`）----

/// 直传 blob（通用通道）：sha256 必须与内容一致（服务端校验），同哈希幂等。
pub(crate) async fn upload_blob(cfg: &SyncConfig, sha: &str, bytes: &[u8]) -> Result<()> {
    upload_blob_inner(cfg, sha, bytes, false).await
}

/// 图片直传（B4 契约②）：`?image=1` 启用服务端魔数门槛（png/jpeg/gif/webp，
/// 拒 SVG/文本）。PC 侧先做同款魔数预检（notes::remote_api），双保险。
pub(crate) async fn upload_blob_image(cfg: &SyncConfig, sha: &str, bytes: &[u8]) -> Result<()> {
    upload_blob_inner(cfg, sha, bytes, true).await
}

async fn upload_blob_inner(cfg: &SyncConfig, sha: &str, bytes: &[u8], image: bool) -> Result<()> {
    let url = format!(
        "{}/api/sync/blobs/{sha}{}",
        cfg.api_base,
        if image { "?image=1" } else { "" }
    );
    let resp = client()
        .put(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .body(bytes.to_vec())
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    if !resp.status().is_success() {
        return Err(Error::Sync(format!("HTTP {}", resp.status())));
    }
    Ok(())
}

/// 取回 blob 字节并校验内容哈希（远端数据不可信）。图片等非 UTF-8 内容用这个。
pub(crate) async fn fetch_blob_bytes(cfg: &SyncConfig, sha: &str) -> Result<Vec<u8>> {
    let url = format!("{}/api/sync/blobs/{sha}", cfg.api_base);
    let resp = client()
        .get(&url)
        .bearer_auth(&cfg.instance_token)
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|cause| Error::Sync(format!("请求失败：{cause}")))?;
    if !resp.status().is_success() {
        return Err(Error::Sync(format!(
            "blob 拉取失败：HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|cause| Error::Sync(format!("blob 读取失败：{cause}")))?;
    let digest = sha_hex(&bytes);
    if digest != sha {
        return Err(Error::Sync(format!(
            "blob 哈希不符：期望 {sha} 实得 {digest}"
        )));
    }
    Ok(bytes.to_vec())
}

/// 取回 blob 文本（>256KiB 正文通道）：字节校验后按 UTF-8 容错解码。
async fn fetch_blob(cfg: &SyncConfig, sha: &str) -> Result<String> {
    let bytes = fetch_blob_bytes(cfg, sha).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 正文里的 `qx-blob:<sha256>` 图片引用（B4 三端统一形式）：去重、保序、
/// 小写归一（服务端 blob 键恒小写）；64 位 hex 边界校验，长串截断不误认。
pub(crate) fn qx_blob_refs(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = body;
    while let Some(pos) = rest.find("qx-blob:") {
        let candidate = &rest[pos + "qx-blob:".len()..];
        let sha: String = candidate.chars().take(64).collect();
        let boundary_ok = candidate
            .chars()
            .nth(64)
            .map(|c| !c.is_ascii_hexdigit())
            .unwrap_or(true);
        if sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) && boundary_ok {
            let sha = sha.to_ascii_lowercase();
            if !out.contains(&sha) {
                out.push(sha);
            }
        }
        rest = candidate;
    }
    out
}

/// 图片魔数 → 扩展名（与服务端 ?image=1 门槛同集合）；未知回退 bin。
pub(crate) fn blob_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "bin"
    }
}

/// blob 本地缓存落点：`assets/blob-<sha>.<ext>`（sha 定名 → 天然去重）。
pub(crate) fn blob_asset_rel(sha: &str, bytes: &[u8]) -> String {
    format!("assets/blob-{sha}.{}", blob_image_ext(bytes))
}

/// 查本地 blob 缓存（任一已知扩展名命中即返回）。
pub(crate) fn find_blob_asset(vault: &Path, sha: &str) -> Option<PathBuf> {
    for ext in ["png", "jpg", "gif", "webp", "bin"] {
        let path = vault.join(format!("assets/blob-{sha}.{ext}"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// blob 落 vault assets/（已有缓存直接复用）；返回相对路径。
pub(crate) fn store_blob_asset(vault: &Path, sha: &str, bytes: &[u8]) -> Result<PathBuf> {
    if let Some(existing) = find_blob_asset(vault, sha) {
        return Ok(existing);
    }
    let rel = blob_asset_rel(sha, bytes);
    let path = vault.join(&rel);
    ensure_parent(&path)?;
    crate::atomic::write(&path, bytes)
        .map_err(|cause| Error::Sync(format!("blob 缓存写入失败：{cause}")))?;
    Ok(path)
}

/// pull 侧图片还原（B4 契约②）：正文引用的 blob 逐个落 assets/，引用形式
/// 不变（⛔ 不改写为相对路径）。best-effort：单个失败跳过，不阻断同步。
async fn restore_note_blobs(cfg: &SyncConfig, body: &str) {
    for sha in qx_blob_refs(body) {
        if find_blob_asset(&cfg.vault, &sha).is_some() {
            continue;
        }
        if let Ok(bytes) = fetch_blob_bytes(cfg, &sha).await {
            let _ = store_blob_asset(&cfg.vault, &sha, &bytes);
        }
    }
}

pub(crate) fn sha_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn entry_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into())
}

fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|cause| Error::Sync(format!("建目录失败：{cause}")))?;
    }
    Ok(())
}

/// 同步 id 合法性：拒绝绝对路径、`..` 与反斜杠（远端数据不可信）。
fn valid_rel_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('/')
        && !id.contains('\\')
        && !id.split('/').any(|part| part == "..")
}

/// entry.id(本地文件名)→ 服务端同步 id:note 经 note_names 反查原 id
/// (PC 原生笔记文件名即 id,映射到自身);kv 即键本身。
pub(crate) fn sync_id_for(state: &SyncState, kind: SyncKind, id: &str) -> String {
    if kind == SyncKind::Note {
        state
            .note_names
            .iter()
            .find(|(_, name)| name.as_str() == id)
            .map(|(sid, _)| sid.clone())
            .unwrap_or_else(|| id.to_owned())
    } else {
        id.to_owned()
    }
}

/// 存量自愈迁移:修复前的 pull 会把 flutter 随机 id 笔记落成无后缀文件
/// (revs/fp 记在该 id 上)。每轮开头把这类存量重命名为规范名并登记映射,
/// 让它们进入新模型;已迁移(note_names 有映射)或文件已不存在时跳过。
/// 迁移失败回退映射登记,不阻塞同步,下轮文件可用时再试。
fn migrate_legacy_note_files(cfg: &SyncConfig, state: &mut SyncState) {
    let legacy: Vec<String> = state
        .revs
        .keys()
        .filter(|id| {
            !id.contains('/') && !id.ends_with(".md") && !state.note_names.contains_key(id.as_str())
        })
        .cloned()
        .collect();
    for id in legacy {
        if !cfg.vault.join(&id).is_file() {
            continue;
        }
        // 迁移时拿不到 title,规范名回退为 <id>.md。
        let Some(new_rel) = note_filename(&mut state.note_names, &id, None) else {
            continue;
        };
        if std::fs::rename(cfg.vault.join(&id), cfg.vault.join(&new_rel)).is_err() {
            state.note_names.remove(&id);
        }
    }
}

/// 服务端随机 id → 本地文件名（带 .md）：已有映射复用（幂等），首次按
/// title 生成、title 空则回退 id；与既有映射值碰撞时追加 -N 消歧。
/// 返回 None 表示 title/id 都无法构成文件名（跳过该行）。
fn note_filename(
    note_names: &mut BTreeMap<String, String>,
    id: &str,
    title: Option<&str>,
) -> Option<String> {
    if let Some(existing) = note_names.get(id) {
        return Some(existing.clone());
    }
    let stem_src = title.map(str::trim).filter(|t| !t.is_empty()).unwrap_or(id);
    let mut stem = sanitize_filename(stem_src);
    if stem.is_empty() {
        stem = sanitize_filename(id);
    }
    if stem.is_empty() {
        return None;
    }
    let mut candidate = format!("{stem}.md");
    let mut seq = 1u32;
    while note_names.values().any(|name| *name == candidate) {
        seq += 1;
        candidate = format!("{stem}-{seq}.md");
    }
    note_names.insert(id.to_owned(), candidate.clone());
    Some(candidate)
}

/// 文件名净化：Windows/Unix 通用非法字符 → '_'、剔除控制符与首尾空白、
/// 去尾部点（Windows 尾点非法）、限 80 字符（给消歧后缀留余量）。
fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => out.push('_'),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    let trimmed = out.trim().trim_end_matches('.').trim();
    if trimmed.chars().count() > 80 {
        trimmed.chars().take(80).collect()
    } else {
        trimmed.to_owned()
    }
}

/// id → 本地绝对路径（note→vault、kv→dsh-home；配合 valid_rel_id 双保险）。
fn resolve_local(cfg: &SyncConfig, id: &str, kind: SyncKind) -> Result<PathBuf> {
    if !valid_rel_id(id) {
        return Err(Error::Sync(format!("非法同步路径：{id}")));
    }
    let root = match kind {
        SyncKind::Note => &cfg.vault,
        SyncKind::Kv => &cfg.dsh_home,
    };
    Ok(root.join(id))
}

// ---------------------------------------------------------------------------
// 笔记元数据纯函数（push/pull 共用，无 IO，可单测）
// ---------------------------------------------------------------------------

/// 同步 id → 文件名 stem（去末段路径与 `.md` 后缀），push 无 frontmatter 时
/// 的 title 兜底，与 pull 落盘文件名规范化同源。
fn id_stem(id: &str) -> String {
    id.rsplit('/')
        .next()
        .unwrap_or(id)
        .trim_end_matches(".md")
        .to_owned()
}

/// 服务端 tags 归一成 `Vec<String>`：兼容数组形态与 JSON 字符串形态
/// （db.rs `SyncChange.tags: String` 存 `to_string(tags)`，changes 原样下发）。
/// 字符串解析失败/非数组非字符串/缺省 → 空（容错，不阻断同步）。
fn remote_tags(raw: Option<&serde_json::Value>) -> Vec<String> {
    match raw {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str::<Vec<String>>(s).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// push payload 的 note 字段（B4：+folder/pinned 透传）：从文件内容解析
/// frontmatter 取 title/tags/folder/pinned；title 缺失或空回退文件名 stem；
/// body 只取剥去 YAML 的正文。
pub(crate) struct NotePushFields {
    pub title: String,
    pub tags: Vec<String>,
    pub body: String,
    pub folder: String,
    pub pinned: bool,
}

fn note_push_fields(id: &str, content: &str) -> NotePushFields {
    let fm = parse_frontmatter_full(content);
    let title = fm
        .as_ref()
        .map(|f| f.title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| id_stem(id));
    NotePushFields {
        title,
        tags: fm.as_ref().map(|f| f.tags.clone()).unwrap_or_default(),
        body: strip_frontmatter(content).to_owned(),
        folder: fm.as_ref().map(|f| f.folder.clone()).unwrap_or_default(),
        pinned: fm.as_ref().is_some_and(|f| f.pinned),
    }
}

/// pull 落盘文本：用服务端 title/tags/folder/pinned compose frontmatter +
/// 纯正文 body。title 空/缺省回退文件名 stem（与 note_filename 落盘名一致）。
fn note_pull_text(
    title: Option<&str>,
    tags: &[String],
    folder: &str,
    pinned: bool,
    fallback_stem: &str,
    body: &str,
) -> String {
    let effective = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(fallback_stem);
    compose_frontmatter_full(effective, tags, None, folder, pinned, body)
}

/// note 语义相等判定（拉取去抖）：忽略 frontmatter 排版与 created 等附加字段，
/// 只比 (title, tags, folder, pinned, 正文)——B4 新字段参与语义（文件夹移动/
/// 置顶是真实变更，不得被去抖吞掉）。无 frontmatter 的本地文件 title 回退
/// 文件名 stem、tags 空、folder ''、pinned false、正文取整文。
fn note_semantically_equal(path: &Path, local: &str, remote: &str) -> bool {
    fn norm(text: &str, fallback_stem: &str) -> (String, Vec<String>, String, bool, String) {
        match parse_frontmatter_full(text) {
            Some(fm) => (
                fm.title,
                fm.tags,
                fm.folder,
                fm.pinned,
                strip_frontmatter(text).to_owned(),
            ),
            None => (
                fallback_stem.to_owned(),
                Vec::new(),
                String::new(),
                false,
                text.to_owned(),
            ),
        }
    }
    let stem = file_stem(path);
    norm(local, &stem) == norm(remote, &stem)
}

/// 路径段百分号编码（URL path 未保留字符直通）。
pub(crate) fn encode_segments(id: &str) -> String {
    id.split('/')
        .map(encode_single_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// 单段值编码：斜杠也转 %2F——kv 路由 `/api/kv/{ns}/{key}` 的 key 是单段
/// 提取（axum Path 解码 %2F 后原样含斜杠进 handler），skills/** 多段键必须整段编码。
fn encode_single_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn state_path(cfg: &SyncConfig) -> PathBuf {
    cfg.vault.join(STATE_FILE)
}

pub(crate) fn load_state(cfg: &SyncConfig) -> SyncState {
    std::fs::read_to_string(state_path(cfg))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub(crate) fn save_state(cfg: &SyncConfig, state: &SyncState) -> Result<()> {
    let text = serde_json::to_string(state).map_err(|cause| Error::Sync(format!("{cause}")))?;
    crate::atomic::write(&state_path(cfg), text.as_bytes())
        .map_err(|cause| Error::Sync(format!("状态写入失败：{cause}")))
}

// ---------------------------------------------------------------------------
// 测试：内存 axum mock 全链 + 白名单规则
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::commands::{
        compose_frontmatter, compose_frontmatter_full, parse_frontmatter, parse_frontmatter_full,
    };
    use axum::body::Bytes;
    use axum::extract::{Path as AxPath, Query, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, put};
    use axum::{Json, Router};
    use std::collections::HashMap;
    use std::sync::Arc;

    /// mock 服务端（忠实模拟 qx-server db.rs/web.rs 真实行为）：
    /// 内存 notes/kv 两表 + change_log + blobs；句柄留给测试注入「另一端」的
    /// 修改与删除。
    /// - notes 表：id → (body 原文, rev)
    /// - kv 表：拼接键 → (value 的 JSON 序列化文本[带引号], rev)——服务端把
    ///   KvPutBody.value 当任意 JSON serde_json::to_vec 存储
    /// - blobs 表：sha256hex → 原始字节（PUT 校验哈希、幂等；note/kv 超限
    ///   正文由 put 侧镜像，模拟服务端 note_put/kv_put 的 blobs 镜像行为）
    /// - log 行：change_json 形状所需的 (kind, id, namespace, key, rev)
    struct Mock {
        notes: Mutex<BTreeMap<String, (String, u64)>>,
        kv: Mutex<BTreeMap<String, (String, u64)>>,
        blobs: Mutex<BTreeMap<String, Vec<u8>>>,
        log: Mutex<Vec<LogEntry>>,
    }

    /// mock 侧镜像：超限正文写入 blobs（模拟服务端 note_put/kv_put 行为）。
    fn mirror_blob(mock: &Mock, content: &str) {
        if content.len() as u64 > MAX_FILE_BYTES {
            mock.blobs
                .lock()
                .unwrap()
                .insert(sha_hex(content.as_bytes()), content.as_bytes().to_vec());
        }
    }

    #[derive(Clone)]
    struct LogEntry {
        kind: &'static str,
        /// 表键（note = id；kv = 拼接键）。
        id: String,
        /// kv 行的 namespace（note 行为空串）。
        ns: String,
        /// kv 行的 key（URL 段，note 行复用 id）。
        key: String,
        /// note 行展示标题（flutter 端 id 与文件名解耦时由行携带）。
        title: String,
        /// note 行标签（服务端存 JSON 文本，changes 行以字符串形态下发）。
        tags: Vec<String>,
        /// B4：note 行 folder/pinned（缺省 ''/false）。
        folder: String,
        pinned: bool,
        /// B4：硬删墓碑标志（DELETE ?hard=1 合成最小墓碑 purged=true）。
        purged: bool,
        rev: u64,
    }

    type Shared = Arc<Mock>;

    async fn changes(
        State(mock): State<Shared>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Json<serde_json::Value> {
        let since: u64 = query
            .get("cursor")
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(0);
        let log = mock.log.lock().unwrap().clone();
        let mut items = Vec::new();
        let mut max_rev = 0u64;
        for entry in log {
            if entry.rev <= since {
                continue;
            }
            max_rev = max_rev.max(entry.rev);
            let stored = match entry.kind {
                "note" => mock.notes.lock().unwrap().get(&entry.id).cloned(),
                _ => mock.kv.lock().unwrap().get(&entry.id).cloned(),
            };
            // 行形状对齐服务端 change_json：note 行带 id、kv 行带 namespace+key；
            // content 统一字段（null = 删除墓碑或超限走 blob），超限行带 contentHash。
            let mut item = if entry.kind == "note" {
                let mut note =
                    serde_json::json!({ "kind": "note", "id": entry.id, "title": entry.title });
                // 忠实服务端：db.rs SyncChange.tags 是 String（to_string(tags)），
                // changes 行原样下发 JSON 字符串文本（非数组）。
                note["tags"] =
                    serde_json::Value::String(serde_json::to_string(&entry.tags).unwrap());
                // B4：folder/pinned/purged 恒带（软删与正常行 purged=false）。
                note["folder"] = serde_json::json!(entry.folder);
                note["pinned"] = serde_json::json!(entry.pinned);
                note["purged"] = serde_json::json!(entry.purged);
                note
            } else {
                serde_json::json!({
                    "kind": "kv", "namespace": entry.ns, "key": entry.key
                })
            };
            item["deleted"] = serde_json::Value::Bool(stored.is_none());
            item["rev"] = serde_json::json!(entry.rev);
            match stored {
                Some((content, _)) => {
                    let bytes = content.as_bytes();
                    item["contentHash"] = serde_json::json!(sha_hex(bytes));
                    // 模拟服务端内联分界：≤ SYNC_INLINE_MAX 内联，超限 content=null。
                    item["content"] = if bytes.len() as u64 > MAX_FILE_BYTES {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(content)
                    };
                }
                // 表里没有 = 删除墓碑（content null，无内容哈希需求）。
                None => item["content"] = serde_json::Value::Null,
            }
            items.push(item);
        }
        Json(serde_json::json!({ "changes": items, "cursor": max_rev }))
    }

    async fn put_note(
        State(mock): State<Shared>,
        AxPath(id): AxPath<String>,
        Json(payload): Json<serde_json::Value>,
    ) -> Response {
        // 忠实服务端 serde：NotePutBody.base_rev 是 i64，显式 null 被 Json
        // extractor 拒（422 Unprocessable Entity）——客户端必须发 0 或省略。
        if payload.get("baseRev") == Some(&serde_json::Value::Null) {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
        // NotePutBody{baseRev,title,tags,body}——正文在 body；超限镜像 blobs
        //（模拟服务端 note_put）。
        let body = payload["body"].as_str().unwrap_or_default().to_owned();
        let title = payload["title"].as_str().unwrap_or_default().to_owned();
        let tags: Vec<String> = payload["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        // B4：folder/pinned 透传（缺省 ''/false，对齐服务端列默认值）。
        let folder = payload["folder"].as_str().unwrap_or_default().to_owned();
        let pinned = payload["pinned"].as_bool().unwrap_or(false);
        mirror_blob(&mock, &body);
        let deleted = payload["deleted"].as_bool().unwrap_or(false);
        put_entry(
            &mock,
            &mock.notes,
            "note",
            &id,
            &id,
            "",
            &body,
            deleted,
            &title,
            &tags,
            &folder,
            pinned,
            payload["baseRev"].as_u64(),
        )
        .await
    }

    async fn put_kv(
        State(mock): State<Shared>,
        AxPath((ns, key)): AxPath<(String, String)>,
        Json(payload): Json<serde_json::Value>,
    ) -> Response {
        // 忠实服务端 serde：KvPutBody.base_rev 是 i64，显式 null→422。
        if payload.get("baseRev") == Some(&serde_json::Value::Null) {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
        // KvPutBody{baseRev,value:任意 JSON}——serde_json::to_vec 存储（字符串带引号）。
        let stored = match payload.get("value") {
            Some(json) => serde_json::to_vec(json)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default(),
            None => String::new(),
        };
        let deleted = payload["deleted"].as_bool().unwrap_or(false);
        let id = format!("{ns}/{key}");
        mirror_blob(&mock, &stored);
        put_entry(
            &mock,
            &mock.kv,
            "kv",
            &id,
            &key,
            &ns,
            &stored,
            deleted,
            "",
            &[],
            "",
            false,
            payload["baseRev"].as_u64(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_entry(
        mock: &Mock,
        table: &Mutex<BTreeMap<String, (String, u64)>>,
        kind: &'static str,
        id: &str,
        key: &str,
        ns: &str,
        content: &str,
        deleted: bool,
        title: &str,
        tags: &[String],
        folder: &str,
        pinned: bool,
        base: Option<u64>,
    ) -> Response {
        let mut guard = table.lock().unwrap();
        match guard.get(id) {
            // CAS：baseRev 与现 rev 不符（含现存在但 base=None）→ 409。
            // 409 body 忠实服务端：{error:"conflict",current:{rev,...}}，无内容。
            Some((_, current_rev)) if base != Some(*current_rev) => {
                let current_rev = *current_rev;
                drop(guard);
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "conflict",
                        "current": { "rev": current_rev }
                    })),
                )
                    .into_response();
            }
            _ => {}
        }
        let rev = match guard.get(id) {
            // rev 语义对齐服务端 note_put/kv_put：命中 = cur_rev + 1，首推 = 1。
            Some((_, current_rev)) => current_rev + 1,
            None => 1,
        };
        if deleted {
            guard.remove(id);
        } else {
            guard.insert(id.to_owned(), (content.to_owned(), rev));
        }
        drop(guard);
        mock.log.lock().unwrap().push(LogEntry {
            kind,
            id: id.to_owned(),
            ns: ns.to_owned(),
            key: key.to_owned(),
            title: title.to_owned(),
            tags: tags.to_vec(),
            folder: folder.to_owned(),
            pinned,
            purged: false,
            rev,
        });
        (StatusCode::OK, Json(serde_json::json!({ "rev": rev }))).into_response()
    }

    /// B4：DELETE /api/notes/{id}?hard=1 → 真删 + purged 墓碑（rev=cur+1，
    /// 最小行 title:''）；不带 hard 软删（保留 title 的墓碑）。未知 id → 404。
    async fn delete_note(
        State(mock): State<Shared>,
        AxPath(id): AxPath<String>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Response {
        let hard = query.get("hard").map(|v| v == "1").unwrap_or(false);
        let cur_rev = {
            let mut guard = mock.notes.lock().unwrap();
            let Some((_, rev)) = guard.get(&id).cloned() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            guard.remove(&id);
            rev
        };
        let prev = mock
            .log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|entry| entry.kind == "note" && entry.id == id)
            .cloned();
        let (title, tags, folder, pinned) = if hard {
            (String::new(), Vec::new(), String::new(), false)
        } else {
            match prev {
                Some(entry) => (entry.title, entry.tags, entry.folder, entry.pinned),
                None => (String::new(), Vec::new(), String::new(), false),
            }
        };
        mock.log.lock().unwrap().push(LogEntry {
            kind: "note",
            id: id.clone(),
            ns: String::new(),
            key: id.clone(),
            title,
            tags,
            folder,
            pinned,
            purged: hard,
            rev: cur_rev + 1,
        });
        (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
    }

    /// blob 拉取：octet-stream，无此 blob 404（对齐服务端 sync_blob_get）。
    async fn blob_get(State(mock): State<Shared>, AxPath(sha): AxPath<String>) -> Response {
        match mock.blobs.lock().unwrap().get(&sha).cloned() {
            Some(bytes) => (
                [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
                bytes,
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    /// blob 上传：校验 sha256 与内容一致、同哈希幂等（对齐服务端 sync_blob_put）。
    /// B4：`?image=1` 启用图片魔数门槛（png/jpeg/gif/webp，拒 SVG/文本→400）。
    async fn blob_put(
        State(mock): State<Shared>,
        AxPath(sha): AxPath<String>,
        Query(query): Query<HashMap<String, String>>,
        body: Bytes,
    ) -> Response {
        if sha_hex(&body) != sha {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "hash mismatch" })),
            )
                .into_response();
        }
        if query.get("image").map(|v| v == "1").unwrap_or(false) {
            let ok = body.starts_with(&[0x89, b'P', b'N', b'G'])
                || body.starts_with(&[0xFF, 0xD8, 0xFF])
                || body.starts_with(b"GIF8")
                || (body.len() >= 12 && &body[..4] == b"RIFF" && &body[8..12] == b"WEBP");
            if !ok {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "not an image" })),
                )
                    .into_response();
            }
        }
        mock.blobs
            .lock()
            .unwrap()
            .entry(sha)
            .or_insert_with(|| body.to_vec());
        (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
    }

    async fn spawn_mock() -> (String, Shared) {
        let mock: Shared = Arc::new(Mock {
            notes: Mutex::new(BTreeMap::new()),
            kv: Mutex::new(BTreeMap::new()),
            blobs: Mutex::new(BTreeMap::new()),
            log: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/api/sync/changes", get(changes))
            .route(
                "/api/notes/{id}",
                put(put_note)
                    .delete(delete_note)
                    .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .route(
                "/api/kv/{ns}/{key}",
                put(put_kv).layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .route(
                "/api/sync/blobs/{sha}",
                get(blob_get)
                    .put(blob_put)
                    .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .with_state(Arc::clone(&mock));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (format!("http://{addr}"), mock)
    }

    fn test_cfg(api_base: &str, vault: &Path, dsh_home: &Path) -> SyncConfig {
        SyncConfig {
            api_base: api_base.to_owned(),
            instance_token: "itok".into(),
            vault: vault.to_path_buf(),
            dsh_home: dsh_home.to_path_buf(),
        }
    }

    /// 测试注入前算「服务端下一 rev」= 当前表内 rev+1（无键=1），
    /// 对齐 note_put/kv_put 的 rev 语义。
    fn next_server_rev(mock: &Mock, id: &str, kind: &str) -> u64 {
        let table = if kind == "note" {
            &mock.notes
        } else {
            &mock.kv
        };
        table
            .lock()
            .unwrap()
            .get(id)
            .map(|(_, rev)| rev + 1)
            .unwrap_or(1)
    }

    /// 测试注入「另一端」的 note 变更 log 行（change_json 的 note 行形状）。
    /// `title` 传空串 = 行不带 title（PC 原生文件名 id 形态）。
    fn push_note_log(mock: &Mock, id: &str, rev: u64) {
        push_note_log_titled(mock, id, rev, "");
    }

    /// 带 title 的注入（flutter 随机 id 形态：id 无 .md、title 独立）。
    fn push_note_log_titled(mock: &Mock, id: &str, rev: u64, title: &str) {
        push_note_log_tagged(mock, id, rev, title, &[]);
    }

    /// 带 title + tags 的注入（验证三端 tags 契约：服务端字符串形态下发）。
    fn push_note_log_tagged(mock: &Mock, id: &str, rev: u64, title: &str, tags: &[String]) {
        push_note_log_full(mock, id, rev, title, tags, "", false);
    }

    /// B4：带 folder/pinned 的注入（验证三端 folder/pinned 契约）。
    fn push_note_log_full(
        mock: &Mock,
        id: &str,
        rev: u64,
        title: &str,
        tags: &[String],
        folder: &str,
        pinned: bool,
    ) {
        mock.log.lock().unwrap().push(LogEntry {
            kind: "note",
            id: id.to_owned(),
            ns: String::new(),
            key: id.to_owned(),
            title: title.to_owned(),
            tags: tags.to_vec(),
            folder: folder.to_owned(),
            pinned,
            purged: false,
            rev,
        });
    }

    /// 测试注入「另一端」的 kv 变更 log 行（表键 = `{ns}/{key}` 拼接）。
    fn push_kv_log(mock: &Mock, ns: &str, key: &str, rev: u64, content: &str) {
        mock.kv
            .lock()
            .unwrap()
            .insert(format!("{ns}/{key}"), (content.to_owned(), rev));
        mock.log.lock().unwrap().push(LogEntry {
            kind: "kv",
            id: format!("{ns}/{key}"),
            ns: ns.to_owned(),
            key: key.to_owned(),
            title: String::new(),
            tags: Vec::new(),
            folder: String::new(),
            pinned: false,
            purged: false,
            rev,
        });
    }

    fn temp_roots(tag: &str) -> (PathBuf, PathBuf) {
        let vault = std::env::temp_dir().join(format!("qx-rsync-{tag}-vault"));
        let dsh = std::env::temp_dir().join(format!("qx-rsync-{tag}-dsh"));
        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(&dsh).unwrap();
        (vault, dsh)
    }

    /// 跨 namespace 同名 key 隔离：settings/AGENTS.md（白名单外，rev 更高）
    /// 不得吃掉 dsh-home/AGENTS.md 的去重位、更不得串写本地——
    /// kv 去重键必须带 namespace；白名单外 ns 的行计 skipped。
    #[tokio::test]
    async fn 跨namespace同名键隔离() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("kv-ns");
        // 故意让白名单外 ns 的行 rev 更高：若去重键丢 namespace，
        // 它会覆盖 dsh-home 行的去重位并把内容串写到本地 AGENTS.md。
        push_kv_log(&mock, "dsh-home", "AGENTS.md", 1, "dsh-home的值");
        push_kv_log(&mock, "settings", "AGENTS.md", 2, "别的ns的值");

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("首轮同步");

        let local = std::fs::read_to_string(dsh.join("AGENTS.md")).unwrap();
        assert_eq!(local, "dsh-home的值", "白名单外 ns 不得串写本地");
        assert_eq!(report.skipped, 1, "settings 行应计 skipped");
        assert_eq!(report.pulled, 1, "dsh-home 行应正常应用");

        // 稳定轮：cursor 已推进，零动作。
        let report2 = run_inner(&cfg).await.expect("稳定轮");
        assert_eq!(report2.pushed, 0);
        assert_eq!(report2.pulled, 0);
        assert_eq!(report2.skipped, 0);

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// skills/** 多段键经 %2F 编码往返：服务端 kv 路由 key 是单段提取，
    /// 客户端多段键（skills/design/SKILL.md）斜杠必须编码 %2F，
    /// 服务端 Path 解码后原样含斜杠落表/回推。
    #[tokio::test]
    async fn skills多段键经百分号编码往返() {
        let (base, mock) = spawn_mock().await;
        let (vault_a, dsh_a) = temp_roots("kv-multipath-a");
        let (vault_b, dsh_b) = temp_roots("kv-multipath-b");
        let skill_rel = "skills/design/SKILL.md";
        let skill_body = "# design skill\n多段键内容\n";
        // skills 白名单扫的是 dsh_home/skills(不是 vault)——文件放 dsh 端。
        std::fs::create_dir_all(dsh_a.join("skills/design")).unwrap();
        std::fs::write(dsh_a.join(skill_rel), skill_body).unwrap();

        let cfg_a = test_cfg(&base, &vault_a, &dsh_a);
        let report_a = run_inner(&cfg_a).await.expect("A 端推送多段键");
        assert_eq!(report_a.pushed, 1, "多段键应推送成功（%2F 编码）");
        let kv_keys: Vec<String> = mock.kv.lock().unwrap().keys().cloned().collect();
        assert!(
            kv_keys.iter().any(|k| k.ends_with("SKILL.md")),
            "服务端应收到含斜杠的键;实际键={kv_keys:?}"
        );

        // B 端（skills 落 dsh_home）拉取：路径应还原为多段目录结构。
        let cfg_b = test_cfg(&base, &vault_b, &dsh_b);
        let report_b = run_inner(&cfg_b).await.expect("B 端拉取多段键");
        assert_eq!(report_b.pulled, 1);
        let landed = dsh_b.join(skill_rel);
        assert_eq!(
            std::fs::read_to_string(&landed).expect("多段路径落地"),
            skill_body,
            "拉取侧应按原多段路径写盘"
        );

        // 双端稳定轮零动作。
        let report_a2 = run_inner(&cfg_a).await.expect("A 端稳定轮");
        assert_eq!(report_a2.pushed, 0);
        assert_eq!(report_a2.pulled, 0);
        let report_b2 = run_inner(&cfg_b).await.expect("B 端稳定轮");
        assert_eq!(report_b2.pushed, 0);
        assert_eq!(report_b2.pulled, 0);

        let _ = std::fs::remove_dir_all(&vault_a);
        let _ = std::fs::remove_dir_all(&dsh_a);
        let _ = std::fs::remove_dir_all(&vault_b);
        let _ = std::fs::remove_dir_all(&dsh_b);
    }

    /// flutter 端随机 id 笔记（id 无 .md 后缀、title 独立字段）跨端互通：
    /// pull 落盘 <sanitize(title)>.md 并记映射；本端编辑后 push 反查回原始
    /// 服务端 id（rev 在原 id 上递增，服务端不得出现「标题.md」新键）。
    #[tokio::test]
    async fn flutter随机id笔记经映射落盘并按原id回推() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("flutter-id-mapping");
        let server_id = "nmwfpkz0j61e0z000";
        mock.notes
            .lock()
            .unwrap()
            .insert(server_id.to_owned(), ("marker from tablet\n".to_owned(), 1));
        push_note_log_titled(&mock, server_id, 1, "手机笔记");

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("拉取 flutter 笔");
        assert_eq!(report.pulled, 1, "随机 id 行应应用");
        let landed = vault.join("手机笔记.md");
        assert_eq!(
            std::fs::read_to_string(&landed).expect("按 title 落盘"),
            compose_frontmatter("手机笔记", &[], None, "marker from tablet\n"),
            "落盘文件名应为 <sanitize(title)>.md，内容含 compose 的 frontmatter"
        );

        // 幂等：重复 pull 不换文件名、不重复应用。
        {
            let report2 = run_inner(&cfg).await.expect("稳定轮");
            assert_eq!(report2.pulled, 0);
            let state = load_state(&cfg);
            assert_eq!(
                state.note_names.get(server_id).map(String::as_str),
                Some("手机笔记.md"),
                "映射应稳定复用"
            );
        }

        // 本端编辑（模拟 NotesPage 修改）→ push 反查回原 id。
        std::fs::write(&landed, "PC 端补充内容\n").unwrap();
        let report3 = run_inner(&cfg).await.expect("编辑后推送");
        assert_eq!(report3.pushed, 1, "编辑应推送");
        {
            let notes = mock.notes.lock().unwrap();
            assert!(notes.contains_key(server_id), "应回推到服务端原始 id 上");
            assert_eq!(notes.get(server_id).unwrap().1, 2, "rev 应在原 id 上递增");
            assert!(
                !notes.contains_key("手机笔记.md"),
                "不得以文件名新建服务端键"
            );
        }

        // 稳定轮零动作（fp 按 server id 记账）。
        let report4 = run_inner(&cfg).await.expect("稳定轮");
        assert_eq!(report4.pushed, 0);
        assert_eq!(report4.pulled, 0);

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// title 碰撞消歧：两个随机 id 同 title → name.md 与 name-2.md 各自落盘。
    #[tokio::test]
    async fn flutter随机id同名标题碰撞消歧() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("flutter-id-collision");
        mock.notes
            .lock()
            .unwrap()
            .insert("id-one".to_owned(), ("内容一\n".to_owned(), 1));
        mock.notes
            .lock()
            .unwrap()
            .insert("id-two".to_owned(), ("内容二\n".to_owned(), 2));
        push_note_log_titled(&mock, "id-one", 1, "同名");
        push_note_log_titled(&mock, "id-two", 2, "同名");

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("拉取碰撞笔记");
        assert_eq!(report.pulled, 2);
        assert_eq!(
            std::fs::read_to_string(vault.join("同名.md")).unwrap(),
            compose_frontmatter("同名", &[], None, "内容一\n")
        );
        assert_eq!(
            std::fs::read_to_string(vault.join("同名-2.md")).unwrap(),
            compose_frontmatter("同名", &[], None, "内容二\n")
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// 大文件（>256KiB 内联阈值）走 blob 通道往返：A 端直传 blob + PUT，
    /// B 端 changes 行 content=null+contentHash → GET blob 落地。
    #[tokio::test]
    async fn 大文件经blob往返同步() {
        let (base, mock) = spawn_mock().await;
        let (vault_a, dsh_a) = temp_roots("blob-a");
        let (vault_b, dsh_b) = temp_roots("blob-b");
        // ~1.2MB 合法 UTF-8 文本（> MAX_FILE_BYTES=256KiB，< blob 上限）。
        let big = "长文内容".repeat(100_000);
        std::fs::write(vault_a.join("big.md"), &big).unwrap();

        let cfg_a = test_cfg(&base, &vault_a, &dsh_a);
        let cfg_b = test_cfg(&base, &vault_b, &dsh_b);
        let report_a = run_inner(&cfg_a).await.expect("A 端推送大文件");
        assert_eq!(report_a.pushed, 1, "大文件应推送成功（blob 通道）");

        let sha = sha_hex(big.as_bytes());
        assert!(
            mock.blobs.lock().unwrap().contains_key(&sha),
            "直传 blob 应已在服务端"
        );

        let report_b = run_inner(&cfg_b).await.expect("B 端拉取");
        assert_eq!(report_b.pulled, 1, "B 端应经 blob 取回大文件");
        assert_eq!(
            std::fs::read_to_string(vault_b.join("big.md")).unwrap(),
            compose_frontmatter("big", &[], None, &big),
            "blob 往返正文应一致（落盘含 compose 的 frontmatter）"
        );

        // 双端各自稳定轮：零动作（B 端 fingerprint 已建立）。
        let report_a2 = run_inner(&cfg_a).await.expect("A 端稳定轮");
        assert_eq!(report_a2.pushed, 0);
        assert_eq!(report_a2.pulled, 0);
        let report_b2 = run_inner(&cfg_b).await.expect("B 端稳定轮");
        assert_eq!(report_b2.pushed, 0, "B 端不应把刚拉回的内容重推");
        assert_eq!(report_b2.pulled, 0);

        let _ = std::fs::remove_dir_all(&vault_a);
        let _ = std::fs::remove_dir_all(&dsh_a);
        let _ = std::fs::remove_dir_all(&vault_b);
        let _ = std::fs::remove_dir_all(&dsh_b);
    }

    /// 存量自愈迁移：修复前的 pull 把 flutter 随机 id 落成无后缀文件
    /// （revs/fp 记在原 id、cursor 已越过）。同步轮开头应重命名为 <id>.md、
    /// 登记 note_names 映射、内容不变，且不向服务端重推；二轮幂等零动作。
    #[tokio::test]
    async fn 存量无后缀笔记自愈迁移() {
        let (base, _mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("legacy-migrate");
        let legacy_id = "nmwfpkz0j61e0z000";
        let body = "marker from tablet";
        std::fs::write(vault.join(legacy_id), body).unwrap();
        // 修复前形态：revs/fp 记在原 id。
        let mut state = load_state(&test_cfg(&base, &vault, &dsh));
        state.revs.insert(legacy_id.to_owned(), 4);
        state
            .fingerprints
            .insert(legacy_id.to_owned(), sha_hex(body.as_bytes()));
        save_state(&test_cfg(&base, &vault, &dsh), &state).unwrap();

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("迁移轮应成功");
        assert_eq!(report.pulled, 0, "无远端变更");
        assert_eq!(report.pushed, 0, "迁移不应向服务端重推");
        assert_eq!(report.deleted_local, 0, "同步 id 口径下不应误报本地删除");
        let migrated = vault.join(format!("{legacy_id}.md"));
        assert!(migrated.is_file(), "应重命名为 <id>.md");
        assert!(!vault.join(legacy_id).exists(), "无后缀文件应已消失");
        assert_eq!(
            std::fs::read(&migrated).unwrap(),
            body.as_bytes(),
            "内容不变"
        );
        let after = load_state(&cfg);
        assert_eq!(
            after.note_names.get(legacy_id).map(String::as_str),
            Some(format!("{legacy_id}.md").as_str()),
            "应登记映射"
        );
        assert_eq!(after.revs.get(legacy_id), Some(&4), "revs 键保持原 id");

        // 二轮幂等零动作。
        let report2 = run_inner(&cfg).await.expect("二轮应成功");
        assert_eq!(report2.pushed, 0);
        assert_eq!(report2.pulled, 0);
        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 首推幂等与远端变更拉取() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("basic");
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        std::fs::write(dsh.join("AGENTS.md"), "rules v1").unwrap();

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("首轮应成功");
        assert_eq!(report.pushed, 2, "一篇笔记 + AGENTS.md");
        let report2 = run_inner(&cfg).await.expect("次轮应成功");
        assert_eq!(report2.pushed, 0, "内容未变不应重推");
        assert_eq!(report2.pulled, 0, "无新变更不应拉到");

        // 「另一端」修改笔记：注入服务端新内容 + log。
        let rev = next_server_rev(&mock, "a.md", "note");
        mock.notes
            .lock()
            .unwrap()
            .insert("a.md".into(), ("服务端新内容".into(), rev));
        push_note_log(&mock, "a.md", rev);

        let report3 = run_inner(&cfg).await.expect("拉取轮应成功");
        assert_eq!(report3.pulled, 1, "应拉到远端变更");
        assert_eq!(
            std::fs::read_to_string(vault.join("a.md")).unwrap(),
            compose_frontmatter("a", &[], None, "服务端新内容"),
            "远端内容应 compose frontmatter 后落地本地"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 拉取遇本地未同步修改写远端副本并保留本地() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("dirty");
        std::fs::write(vault.join("a.md"), "本地未推送的修改").unwrap();

        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首轮推上去");
        // 另一端改同一条。
        let rev = next_server_rev(&mock, "a.md", "note");
        mock.notes
            .lock()
            .unwrap()
            .insert("a.md".into(), ("另一端的改动".into(), rev));
        push_note_log(&mock, "a.md", rev);

        // 本地也改（dirty）。
        std::fs::write(vault.join("a.md"), "本地第二轮修改").unwrap();
        let report = run_inner(&cfg).await.expect("冲突轮应完成");
        assert_eq!(report.local_conflicts, 1, "应识别本地 dirty 冲突");
        assert!(
            std::fs::read_to_string(vault.join("a.md"))
                .unwrap()
                .contains("本地第二轮修改"),
            "本地文件必须保留"
        );
        let entries: Vec<String> = std::fs::read_dir(&vault)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let remote_copy = entries
            .iter()
            .find(|n| n.contains("remote-conflict"))
            .expect("应有远端内容副本");
        assert_eq!(
            std::fs::read_to_string(vault.join(remote_copy)).unwrap(),
            compose_frontmatter("a", &[], None, "另一端的改动"),
            "副本必须保留远端内容（compose 后形态）"
        );

        // 同一轮内收敛：冲突（远端落副本、本地保留）后以新 baseRev
        // 覆盖服务端（后写者赢）。
        assert_eq!(report.pushed, 1, "本地修改应推上服务端");
        assert_eq!(
            mock.notes.lock().unwrap().get("a.md").unwrap().0,
            "本地第二轮修改"
        );

        // 再一轮：全量稳定，无新动作。
        let report2 = run_inner(&cfg).await.expect("稳定轮应成功");
        assert_eq!(report2.pushed, 0, "稳定后不应重推");
        assert_eq!(report2.pulled, 0, "稳定后不应再拉到");

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 推送409基准推进经拉取收敛() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("push409");
        std::fs::write(vault.join("a.md"), "版本一").unwrap();
        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首轮成功");
        let server_rev = mock.notes.lock().unwrap().get("a.md").unwrap().1;

        // 手动破坏 CAS 基准（revs 删掉 → baseRev=0 而服务端已存在 → 409），
        // 保持指纹为旧内容以让变更检测放行；cursor 推进让 pull 侧无新变更
        // （模拟「基准记录丢失」的推送窗口冲突：服务端 409 不含内容，
        // 客户端只能推进基准、本地不动，下一轮以新 baseRev 覆盖收敛）。
        let state_path = vault.join(STATE_FILE);
        let mut state: SyncState =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        state.revs.remove("a.md");
        // cursor 同时推到 a.md 的当前 rev：吞掉本端自己产生的 log 条目
        // （真实对应「pull 已推进游标但 revs 基准单独丢失」——下一轮 pull
        // 无新变更，baseRev 缺失直达 409，走「基准推进→新 baseRev 覆盖」收敛）。
        state.cursor = server_rev;
        std::fs::write(&state_path, serde_json::to_string(&state).unwrap()).unwrap();
        std::fs::write(vault.join("a.md"), "版本二").unwrap();

        let report = run_inner(&cfg).await.expect("冲突轮应完成而不报错");
        assert_eq!(report.conflicts, 1, "应发生一次推送冲突");
        let entries: Vec<String> = std::fs::read_dir(&vault)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !entries.iter().any(|n| n.contains("-conflict-")),
            "服务端 409 无内容，不应产生任何冲突副本"
        );
        assert_eq!(
            std::fs::read_to_string(vault.join("a.md")).unwrap(),
            "版本二",
            "本地文件必须不动（提交内容不丢）"
        );
        let state: SyncState =
            serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
        assert_eq!(
            state.revs.get("a.md"),
            Some(&server_rev),
            "409 后基准应推进到服务端 rev"
        );

        // 下一轮：pull 无新变更（cursor 已在最新），push 以新 baseRev 过 CAS 覆盖。
        let report2 = run_inner(&cfg).await.expect("收敛轮应成功");
        assert_eq!(report2.pushed, 1, "新基准应让本地修改覆盖服务端");
        assert_eq!(
            mock.notes.lock().unwrap().get("a.md").unwrap().0,
            "版本二",
            "服务端应收敛到本地修改"
        );

        // 再一轮：全量稳定，无新动作。
        let report3 = run_inner(&cfg).await.expect("稳定轮应成功");
        assert_eq!(report3.pushed, 0, "稳定后不应重推");
        assert_eq!(report3.conflicts, 0, "稳定后不应再有冲突");

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[tokio::test]
    async fn 远端删除备份进回收目录() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("del");
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首轮推上去");

        // 另一端删除：表移除 + log 注入删除变更。
        mock.notes.lock().unwrap().remove("a.md");
        let rev = next_server_rev(&mock, "a.md", "note");
        push_note_log(&mock, "a.md", rev);

        let report = run_inner(&cfg).await.expect("删除轮应成功");
        assert_eq!(report.pulled, 1, "应应用删除变更");
        assert!(!vault.join("a.md").exists(), "本地文件应删除");
        let trash = vault.join(".trash");
        let backed: Vec<String> = std::fs::read_dir(&trash)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            backed
                .iter()
                .any(|n| n.starts_with("remote-") && n.contains("a.md")),
            "删除前应备份进 .trash，实际 {backed:?}"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    #[test]
    fn 白名单与排除规则() {
        let (vault, dsh) = temp_roots("wl");
        std::fs::create_dir_all(vault.join(".trash")).unwrap();
        std::fs::create_dir_all(dsh.join("skills").join("ok").join("node_modules")).unwrap();
        std::fs::create_dir_all(dsh.join("skills").join("hidden")).unwrap();
        std::fs::write(vault.join("keep.md"), "x").unwrap();
        std::fs::write(vault.join("keep-conflict-20261114010101.md"), "snapshot").unwrap();
        std::fs::write(vault.join(".hidden.md"), "x").unwrap();
        std::fs::write(vault.join(".trash").join("gone.md"), "x").unwrap();
        std::fs::write(vault.join("notes.txt"), "x").unwrap();
        std::fs::write(vault.join(STATE_FILE), "{}").unwrap();
        std::fs::write(dsh.join("AGENTS.md"), "r").unwrap();
        std::fs::write(dsh.join("SECRET.txt"), "credential").unwrap();
        std::fs::write(dsh.join("skills").join("ok").join("SKILL.md"), "s").unwrap();
        std::fs::write(
            dsh.join("skills")
                .join("ok")
                .join("node_modules")
                .join("dep.js"),
            "d",
        )
        .unwrap();
        std::fs::write(dsh.join("skills").join("hidden").join(".env"), "k=1").unwrap();

        let cfg = SyncConfig {
            api_base: "http://127.0.0.1:1".into(),
            instance_token: "t".into(),
            vault: vault.clone(),
            dsh_home: dsh.clone(),
        };
        let mut skipped = 0;
        let ids: Vec<String> = collect_entries(&cfg, &mut skipped)
            .into_iter()
            .map(|entry| entry.id)
            .collect();
        assert!(ids.contains(&"keep.md".to_owned()), "普通笔记应收录");
        assert!(
            !ids.iter().any(|id| id.contains("-conflict-")),
            "冲突安全网副本不上传"
        );
        assert!(ids.contains(&"AGENTS.md".to_owned()));
        assert!(
            ids.iter().any(|id| id == "skills/ok/SKILL.md"),
            "skills 文件应收录，实际 {ids:?}"
        );
        assert!(!ids.iter().any(|id| id.contains(".hidden")), "隐藏文件排除");
        assert!(!ids.iter().any(|id| id.contains(".trash")), ".trash 排除");
        assert!(
            !ids.iter().any(|id| id.ends_with(".txt")),
            "非 md 笔记排除（含 STATE_FILE 不受影响）"
        );
        assert!(
            !ids.iter().any(|id| id.contains("node_modules")),
            "node_modules 排除"
        );
        assert!(
            !ids.iter().any(|id| id.contains("SECRET")),
            "白名单外文件不上传（凭据绝缘）"
        );
        assert!(
            !ids.iter().any(|id| id.contains(".env")),
            "隐藏 skills 文件排除"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    // -----------------------------------------------------------------------
    // 笔记元数据纯函数单测（docs/34 §1.1：push 解析 frontmatter / pull compose）
    // -----------------------------------------------------------------------

    /// push payload 构造：title/tags 取自 frontmatter，body 只发剥去 YAML 的正文。
    #[test]
    fn push_fields_解析frontmatter且body无yaml() {
        let content =
            "---\ntitle: 我的笔记\ntags: [rust, 工具]\ncreated: 2026-09-03\n---\n\n# 标题\n\n正文段落\n";
        let fields = note_push_fields("我的笔记.md", content);
        assert_eq!(fields.title, "我的笔记");
        assert_eq!(fields.tags, vec!["rust".to_owned(), "工具".to_owned()]);
        assert_eq!(
            fields.body, "# 标题\n\n正文段落\n",
            "body 应为纯 markdown 正文"
        );
        assert!(
            !fields.body.contains("---"),
            "body 不得含 frontmatter 分隔符"
        );
        assert!(!fields.body.contains("title:"), "body 不得含 YAML title 行");
        assert!(!fields.body.contains("tags:"), "body 不得含 YAML tags 行");
        assert_eq!(fields.folder, "", "无 folder 字段缺省空串");
        assert!(!fields.pinned, "无 pinned 字段缺省 false");
    }

    /// 无 frontmatter 文件兜底：title 回退文件名 stem（去路径与 .md），tags 空。
    #[test]
    fn push_fields_无frontmatter回退stem() {
        let fields = note_push_fields("目录/我的笔记.md", "纯正文没有frontmatter\n");
        assert_eq!(fields.title, "我的笔记");
        assert!(fields.tags.is_empty());
        assert_eq!(fields.body, "纯正文没有frontmatter\n");
    }

    /// frontmatter 存在但 title 空：title 回退 stem，tags 仍保留。
    #[test]
    fn push_fields_空title回退stem保留tags() {
        let content = "---\ntitle: \ntags: [仅标签]\n---\n\nbody\n";
        let fields = note_push_fields("路径/笔记.md", content);
        assert_eq!(fields.title, "笔记");
        assert_eq!(fields.tags, vec!["仅标签".to_owned()]);
        assert_eq!(fields.body, "body\n");
    }

    /// 服务端 tags 两形态容错：数组直取；JSON 字符串解析；非法/缺省→空。
    #[test]
    fn remote_tags_兼容数组与字符串形态() {
        let arr = serde_json::json!(["a", "b"]);
        assert_eq!(
            remote_tags(Some(&arr)),
            vec!["a".to_owned(), "b".to_owned()]
        );
        // 服务端 db.rs SyncChange.tags 是 String（to_string(tags)）→ 线上字符串形态。
        let s = serde_json::json!("[\"a\",\"b\"]");
        assert_eq!(remote_tags(Some(&s)), vec!["a".to_owned(), "b".to_owned()]);
        let bad = serde_json::json!("not json");
        assert!(remote_tags(Some(&bad)).is_empty(), "非法字符串容错为空");
        let num = serde_json::json!(5);
        assert!(remote_tags(Some(&num)).is_empty(), "非数组非字符串容错为空");
        assert!(remote_tags(None).is_empty(), "缺省容错为空");
        let mixed = serde_json::json!(["a", 3]);
        assert_eq!(
            remote_tags(Some(&mixed)),
            vec!["a".to_owned()],
            "非字符串元素跳过"
        );
    }

    /// round-trip：本地文件 → push fields → pull compose → 与原文语义一致。
    #[test]
    fn pull_compose_roundtrip语义一致() {
        let tags = vec!["a".to_owned(), "b".to_owned()];
        let original = compose_frontmatter("往返笔记", &tags, Some("2026-01-01"), "正文\n");
        let fields = note_push_fields("往返笔记.md", &original);
        let pulled = note_pull_text(
            Some(&fields.title),
            &fields.tags,
            "",
            false,
            "往返笔记",
            &fields.body,
        );
        let (rt, rtags) = parse_frontmatter(&pulled).expect("compose 应可解析");
        assert_eq!(rt, "往返笔记");
        assert_eq!(rtags, tags);
        assert_eq!(strip_frontmatter(&pulled), "正文\n");
        // 原文含 created、compose 不含——语义去抖应判相等（不丢 created 的根据）。
        assert!(
            note_semantically_equal(Path::new("往返笔记.md"), &original, &pulled),
            "round-trip 语义应一致（忽略 created）"
        );
    }

    /// pull title 空/缺省/纯空白回退文件名 stem。
    #[test]
    fn pull_text_title空回退stem() {
        for t in [None, Some(""), Some("   ")] {
            let text = note_pull_text(t, &[], "", false, "兜底", "b");
            let (title, _) = parse_frontmatter(&text).unwrap();
            assert_eq!(title, "兜底", "title={t:?} 应回退 stem");
        }
        let text = note_pull_text(Some("真标题"), &[], "", false, "兜底", "b");
        assert_eq!(parse_frontmatter(&text).unwrap().0, "真标题");
    }

    /// 语义去抖：忽略 created 与排版差异；正文不同则不相等；无 frontmatter 本地
    /// 文件按 stem/[]/整文归一后与 compose 远端文本相等。
    #[test]
    fn 语义去抖_忽略created与排版() {
        let tags = vec!["生活".to_owned()];
        let local = compose_frontmatter("日记", &tags, Some("2026-11-16"), "今天天气好\n");
        let remote = note_pull_text(Some("日记"), &tags, "", false, "日记", "今天天气好\n");
        assert!(note_semantically_equal(
            Path::new("日记.md"),
            &local,
            &remote
        ));
        let remote_diff = note_pull_text(Some("日记"), &tags, "", false, "日记", "别的正文\n");
        assert!(!note_semantically_equal(
            Path::new("日记.md"),
            &local,
            &remote_diff
        ));
        // 本地无 frontmatter（旧文件）：title 回退 stem、tags 空、正文整文。
        let plain = "今天天气好\n";
        let remote_plain = note_pull_text(Some("日记"), &[], "", false, "日记", "今天天气好\n");
        assert!(note_semantically_equal(
            Path::new("日记.md"),
            plain,
            &remote_plain
        ));
    }

    /// 集成：带 tags 笔记跨端往返——A push 发真数组 tags + 纯正文 body，
    /// B pull 经服务端字符串形态 tags compose 回 frontmatter，三端语义对齐。
    #[tokio::test]
    async fn 带tags笔记跨端往返() {
        let (base, mock) = spawn_mock().await;
        let (vault_a, dsh_a) = temp_roots("tags-rt-a");
        let (vault_b, dsh_b) = temp_roots("tags-rt-b");
        let tags = vec!["旅行".to_owned(), "2026".to_owned()];
        let local = compose_frontmatter("旅行计划", &tags, Some("2026-11-16"), "正文内容\n");
        std::fs::write(vault_a.join("旅行计划.md"), &local).unwrap();

        // A 端推送。
        let cfg_a = test_cfg(&base, &vault_a, &dsh_a);
        let report_a = run_inner(&cfg_a).await.expect("A 推送");
        assert_eq!(report_a.pushed, 1);
        {
            let notes = mock.notes.lock().unwrap();
            assert_eq!(
                notes.get("旅行计划.md").unwrap().0,
                "正文内容\n",
                "服务端 body 应为纯正文（不含 frontmatter）"
            );
        }
        {
            let log = mock.log.lock().unwrap();
            let entry = log
                .iter()
                .find(|e| e.kind == "note" && e.id == "旅行计划.md")
                .expect("push 应记 note log");
            assert_eq!(entry.title, "旅行计划", "push title 取自 frontmatter");
            assert_eq!(entry.tags, tags, "push tags 应发真数组并被服务端收下");
        }

        // B 端拉取（changes 行 tags 为服务端字符串形态）。
        let cfg_b = test_cfg(&base, &vault_b, &dsh_b);
        let report_b = run_inner(&cfg_b).await.expect("B 拉取");
        assert_eq!(report_b.pulled, 1);
        let landed = std::fs::read_to_string(vault_b.join("旅行计划.md")).unwrap();
        let (title, ltags) = parse_frontmatter(&landed).expect("落盘应含 frontmatter");
        assert_eq!(title, "旅行计划");
        assert_eq!(ltags, tags, "pull 应把服务端字符串 tags 解析回数组");
        assert_eq!(strip_frontmatter(&landed), "正文内容\n");

        // B 稳定轮零动作（语义去抖：compose 无 created 但本地也无，字节即相等）。
        let report_b2 = run_inner(&cfg_b).await.expect("B 稳定轮");
        assert_eq!(report_b2.pulled, 0);
        assert_eq!(report_b2.pushed, 0);

        let _ = std::fs::remove_dir_all(&vault_a);
        let _ = std::fs::remove_dir_all(&dsh_a);
        let _ = std::fs::remove_dir_all(&vault_b);
        let _ = std::fs::remove_dir_all(&dsh_b);
    }

    /// 集成：回拉自身推送不丢 created——compose 不含 created，语义去抖判未变更，
    /// 本地文件（含 created）原样保留，零拉取零推送。
    #[tokio::test]
    async fn 回拉自身推送保留created字段() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("created-keep");
        let tags = vec!["生活".to_owned()];
        let original = compose_frontmatter("日记", &tags, Some("2026-11-16"), "今天天气好\n");
        std::fs::write(vault.join("日记.md"), &original).unwrap();
        let cfg = test_cfg(&base, &vault, &dsh);

        let report1 = run_inner(&cfg).await.expect("首推");
        assert_eq!(report1.pushed, 1);
        assert_eq!(
            mock.notes.lock().unwrap().get("日记.md").unwrap().0,
            "今天天气好\n",
            "push body 剥去 frontmatter"
        );

        // 第二轮：pull 看到自身推送的 log（compose 无 created），语义相等→不覆盖。
        let report2 = run_inner(&cfg).await.expect("回拉自身推送");
        assert_eq!(report2.pulled, 0, "语义去抖应判未变更");
        assert_eq!(report2.pushed, 0);
        assert_eq!(
            std::fs::read_to_string(vault.join("日记.md")).unwrap(),
            original,
            "本地 created 字段必须原样保留，不被 compose 覆盖"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    // -----------------------------------------------------------------------
    // B4：folder/pinned 透传、qx-blob 图片、硬删墓碑
    // -----------------------------------------------------------------------

    /// 契约①：folder/pinned push 透传 + pull compose 落盘 + 移动跨端收敛。
    #[tokio::test]
    async fn folder_pinned跨端往返与移动收敛() {
        let (base, mock) = spawn_mock().await;
        let (vault_a, dsh_a) = temp_roots("folder-rt-a");
        let (vault_b, dsh_b) = temp_roots("folder-rt-b");
        let tags = vec!["旅行".to_owned()];
        let local = compose_frontmatter_full(
            "旅行计划",
            &tags,
            Some("2026-11-16"),
            "生活/旅行",
            true,
            "正文内容\n",
        );
        std::fs::write(vault_a.join("旅行计划.md"), &local).unwrap();

        let cfg_a = test_cfg(&base, &vault_a, &dsh_a);
        let report_a = run_inner(&cfg_a).await.expect("A 推送");
        assert_eq!(report_a.pushed, 1);
        {
            let log = mock.log.lock().unwrap();
            let entry = log
                .iter()
                .find(|e| e.kind == "note" && e.id == "旅行计划.md")
                .expect("push 应记 note log");
            assert_eq!(entry.folder, "生活/旅行", "push folder 透传");
            assert!(entry.pinned, "push pinned 透传");
        }

        let cfg_b = test_cfg(&base, &vault_b, &dsh_b);
        let report_b = run_inner(&cfg_b).await.expect("B 拉取");
        assert_eq!(report_b.pulled, 1);
        let landed = std::fs::read_to_string(vault_b.join("旅行计划.md")).unwrap();
        let fm = parse_frontmatter_full(&landed).expect("落盘应含 frontmatter");
        assert_eq!(fm.folder, "生活/旅行", "pull compose 回 folder");
        assert!(fm.pinned, "pull compose 回 pinned");
        assert_eq!(strip_frontmatter(&landed), "正文内容\n");

        // B 稳定轮零动作（语义去抖含新字段，compose 与本地语义一致）。
        let report_b2 = run_inner(&cfg_b).await.expect("B 稳定轮");
        assert_eq!((report_b2.pulled, report_b2.pushed), (0, 0));

        // B 移动文件夹 → 推送 → A 拉取收敛（移动是真实变更，不得被去抖吞掉）。
        let moved = compose_frontmatter_full("旅行计划", &tags, None, "归档", true, "正文内容\n");
        std::fs::write(vault_b.join("旅行计划.md"), &moved).unwrap();
        let report_b3 = run_inner(&cfg_b).await.expect("B 移动推送");
        assert_eq!(report_b3.pushed, 1);
        let report_a2 = run_inner(&cfg_a).await.expect("A 拉取移动");
        assert_eq!(report_a2.pulled, 1);
        let landed_a = std::fs::read_to_string(vault_a.join("旅行计划.md")).unwrap();
        assert_eq!(parse_frontmatter_full(&landed_a).unwrap().folder, "归档");

        let _ = std::fs::remove_dir_all(&vault_a);
        let _ = std::fs::remove_dir_all(&dsh_a);
        let _ = std::fs::remove_dir_all(&vault_b);
        let _ = std::fs::remove_dir_all(&dsh_b);
    }

    /// 契约①：语义去抖五元组——folder/pinned 参与比较，仅 created 差异仍相等。
    #[test]
    fn 语义去抖_folder与pinned参与() {
        let tags = vec!["t".to_owned()];
        let local =
            compose_frontmatter_full("n", &tags, Some("2026-11-16"), "工作", true, "body\n");
        let same = note_pull_text(Some("n"), &tags, "工作", true, "n", "body\n");
        assert!(note_semantically_equal(Path::new("n.md"), &local, &same));
        let moved = note_pull_text(Some("n"), &tags, "归档", true, "n", "body\n");
        assert!(
            !note_semantically_equal(Path::new("n.md"), &local, &moved),
            "folder 变化是真实变更"
        );
        let unpinned = note_pull_text(Some("n"), &tags, "工作", false, "n", "body\n");
        assert!(
            !note_semantically_equal(Path::new("n.md"), &local, &unpinned),
            "pinned 变化是真实变更"
        );
    }

    /// 契约②：qx-blob 引用提取——去重保序、大小写归一、64hex 边界校验。
    #[test]
    fn qx_blob_refs_去重与边界() {
        let sha = "a".repeat(64);
        let sha2 = "b".repeat(64);
        let body = format!("![x](qx-blob:{sha}) 文本 qx-blob:{sha2} 再来 qx-blob:{sha}");
        assert_eq!(qx_blob_refs(&body), vec![sha.clone(), sha2.clone()]);
        // 大写归一为小写。
        let upper = "B".repeat(64);
        assert_eq!(qx_blob_refs(&format!("qx-blob:{upper}")), vec![sha2]);
        // 第 65 字符仍是 hex → 不是合法 sha 引用。
        let long = "c".repeat(65);
        assert!(qx_blob_refs(&format!("qx-blob:{long}")).is_empty());
        // 非 hex / 长度不足 → 跳过。
        assert!(qx_blob_refs("qx-blob:zzz").is_empty());
        assert!(qx_blob_refs("qx-blob:abc").is_empty());
        assert!(qx_blob_refs("没有引用").is_empty());
    }

    /// 契约②：pull 侧远端 blob 还原到 vault assets/，正文引用形式不变。
    #[tokio::test]
    async fn pull笔记blob还原到assets() {
        let (base, mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("blob-restore");
        let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        let sha = sha_hex(&png);
        mock.blobs.lock().unwrap().insert(sha.clone(), png.clone());
        let body = format!("图片 ![img](qx-blob:{sha}) 结束\n");
        mock.notes
            .lock()
            .unwrap()
            .insert("pic.md".to_owned(), (body, 1));
        push_note_log_full(&mock, "pic.md", 1, "pic", &[], "", false);

        let cfg = test_cfg(&base, &vault, &dsh);
        let report = run_inner(&cfg).await.expect("拉取");
        assert_eq!(report.pulled, 1);
        let landed = std::fs::read_to_string(vault.join("pic.md")).unwrap();
        assert!(
            landed.contains(&format!("qx-blob:{sha}")),
            "引用形式必须保持 qx-blob 不变"
        );
        let asset = vault.join(format!("assets/blob-{sha}.png"));
        assert!(asset.exists(), "blob 应还原到 assets/");
        assert_eq!(std::fs::read(&asset).unwrap(), png);

        // 第二轮：缓存命中不重拉，零动作。
        let report2 = run_inner(&cfg).await.expect("稳定轮");
        assert_eq!((report2.pulled, report2.pushed), (0, 0));

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// 契约④：purged=true 硬删墓碑→本地真删 + .trash 同名备份清除、重拉不带回；
    /// purged=false 软删墓碑→备份语义不变。
    #[tokio::test]
    async fn 硬删墓碑真删_软删保留备份() {
        let (base, _mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("hard-soft-del");
        std::fs::write(
            vault.join("gone.md"),
            compose_frontmatter("gone", &[], None, "a\n"),
        )
        .unwrap();
        std::fs::write(
            vault.join("soft.md"),
            compose_frontmatter("soft", &[], None, "b\n"),
        )
        .unwrap();
        let cfg = test_cfg(&base, &vault, &dsh);
        run_inner(&cfg).await.expect("首推");
        // 预置 .trash 同名软删备份（硬删应连带清除）。
        let trash = vault.join(".trash");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(trash.join("remote-20260101000000-gone.md"), "旧备份").unwrap();

        let hard = client()
            .delete(format!("{base}/api/notes/gone.md?hard=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(hard.status().as_u16(), 200);
        let soft = client()
            .delete(format!("{base}/api/notes/soft.md"))
            .send()
            .await
            .unwrap();
        assert_eq!(soft.status().as_u16(), 200);

        let report = run_inner(&cfg).await.expect("拉墓碑");
        assert_eq!(report.pulled, 2);
        assert!(!vault.join("gone.md").exists(), "硬删应真删");
        assert!(
            !trash.join("remote-20260101000000-gone.md").exists(),
            "硬删应清 .trash 同名备份"
        );
        assert!(!vault.join("soft.md").exists());
        let backups: Vec<String> = std::fs::read_dir(&trash)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with("-soft.md"))
            .collect();
        assert_eq!(backups.len(), 1, "软删应保留 .trash 备份");

        // 重拉不带回硬删笔记。
        let report2 = run_inner(&cfg).await.expect("稳定轮");
        assert_eq!(report2.pulled, 0);
        assert!(!vault.join("gone.md").exists());

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// 契约②：图片上传走 ?image=1 魔数门槛（png 过、SVG 拒）；通用通道不受影响。
    #[tokio::test]
    async fn upload_blob_image魔数门槛() {
        let (base, _mock) = spawn_mock().await;
        let (vault, dsh) = temp_roots("blob-image");
        let cfg = test_cfg(&base, &vault, &dsh);
        let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 9];
        let sha = sha_hex(&png);
        upload_blob_image(&cfg, &sha, &png)
            .await
            .expect("png 应通过");
        assert_eq!(fetch_blob_bytes(&cfg, &sha).await.unwrap(), png);
        upload_blob_image(&cfg, &sha, &png)
            .await
            .expect("同哈希幂等");
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'></svg>";
        let bad_sha = sha_hex(svg);
        assert!(
            upload_blob_image(&cfg, &bad_sha, svg).await.is_err(),
            "SVG 应被魔数门槛拒绝"
        );
        upload_blob(&cfg, &bad_sha, svg)
            .await
            .expect("通用通道（无 image 旗标）应接受文本");

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }

    /// 契约④（b4-server 补充）：硬删后历史软删条目也会合成 purged=true，
    /// 全量重拉可能收到重复 purged 墓碑——硬删必须幂等：文件缺失 Ok(false)
    /// 不报错；.trash 同名备份首轮即清。
    #[test]
    fn 硬删幂等_重复purged墓碑() {
        let (vault, dsh) = temp_roots("hard-idempotent");
        let cfg = test_cfg("http://127.0.0.1:0", &vault, &dsh);
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::write(vault.join("gone.md"), "x").unwrap();
        let trash = vault.join(TRASH_DIR);
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(trash.join("remote-20260101000000-gone.md"), "x").unwrap();

        assert!(apply_remote_deletion(&cfg, "gone.md", SyncKind::Note, true).unwrap());
        // 第二条墓碑（历史软删条目合成 purged）：文件已缺失，不得报错。
        assert!(!apply_remote_deletion(&cfg, "gone.md", SyncKind::Note, true).unwrap());
        assert!(
            !trash.join("remote-20260101000000-gone.md").exists(),
            "硬删应清 .trash 同名备份"
        );

        let _ = std::fs::remove_dir_all(&vault);
        let _ = std::fs::remove_dir_all(&dsh);
    }
}
