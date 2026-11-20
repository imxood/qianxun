//! 状态层（docs/19 §6）：rusqlite + WAL + 顺序迁移。
//!
//! 规模（≤4 实例 × ≤几十设备）用一把 `Mutex<Connection>` 串行化全部读写——
//! 单条操作微秒级，锁竞争可忽略；等价于设计文档的「单写者 actor」语义，
//! 不引连接池/ORM。敏感字段只存哈希。

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::crypto::{self, constant_time_eq};
use crate::protocol::DeviceInfo;

/// 笔记旧态快照行：(title, tags, folder, content_hash, content)。
type NoteSnapshotRow = (String, String, String, String, Option<Vec<u8>>);

/// 实例（一台跑千寻的 PC）的注册记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceRow {
    pub id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    /// token 过期时刻（unix 秒）；None = 不过期（v6 前的存量行默认如此）。
    pub expires_at: Option<i64>,
}

/// 一条审计事件（控制台审计页与 CSV 导出共用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRow {
    pub id: i64,
    pub at: i64,
    pub instance_id: Option<String>,
    pub device_id: Option<String>,
    pub event: String,
    pub detail_json: String,
}

/// KV 浏览行（console 只读列表用，不带正文）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvEntry {
    pub namespace: String,
    pub key: String,
    pub rev: i64,
    pub updated_by: String,
    pub updated_at: i64,
    pub size: i64,
}

/// KV 单键全文（console 查看用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvValue {
    pub rev: i64,
    pub deleted: bool,
    pub value: Option<Vec<u8>>,
    pub updated_by: String,
    pub updated_at: i64,
}

/// console 会话列表行（只暴露哈希与元数据，明文 token 不出库）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_seen_at: i64,
    pub last_ip: Option<String>,
}

/// 一条待落库的小时桶（聚合后写入，UPSERT 累加）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricRow {
    pub bucket: i64,
    pub instance_id: String,
    pub device_id: String,
    pub class: String,
    pub bytes: u64,
    pub rejected: u64,
    pub shed: u64,
}

/// 配对码状态（控制台弹层状态机，docs/20 §4.9）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairState {
    Pending { expires_at: i64 },
    Used { device_name: Option<String> },
    Expired,
    Unknown,
}

/// 设备（手机等消费端）的注册记录；token 只存哈希。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub revoked: bool,
    /// 最近一次带鉴权的来源 IP（控制台「来源 IP」列）。
    pub last_ip: Option<String>,
    pub credential_issued_at: Option<i64>,
    pub credential_expires_at: Option<i64>,
    /// 掩码后的凭据提示（`dv_abcd…wxyz`）；明文只在签发那刻可见。
    pub credential_hint: Option<String>,
}

/// 设备凭据有效期：30 天（预览口径「签发至 11-08」）。
pub const DEVICE_CREDENTIAL_TTL: i64 = 30 * 86400;

/// 增量内联上限：≤ 此字节数的笔记正文/键值随 /api/sync/changes 直接返回；
/// 超出的改走 blob（按 content_hash 取 /api/sync/blobs/{sha256}）。
pub const SYNC_INLINE_MAX: usize = 256 * 1024;

/// 每篇笔记保留的历史快照上限（B4）：超出删最旧 rev。
pub const NOTE_VERSIONS_MAX: i64 = 50;

/// 同步写结果：CAS 命中返回新版本；base_rev 不匹配返回服务端当前态（HTTP 层转 409）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncWrite {
    Applied {
        rev: i64,
        updated_at: i64,
    },
    Conflict {
        rev: i64,
        updated_at: i64,
        content_hash: String,
    },
}

/// 一条增量（/api/sync/changes 的行）。kind = "note" | "kv"；content 仅在
/// 未删除且 ≤ SYNC_INLINE_MAX 时内联，否则取 blob。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncChange {
    pub cursor: i64,
    pub kind: String,
    pub namespace: String,
    pub key: String,
    pub rev: i64,
    pub deleted: bool,
    pub updated_at: i64,
    pub title: String,
    pub tags: String,
    /// 文件夹路径（B4，'' = 根）；子文件夹以 '/' 分层。
    pub folder: String,
    /// 置顶（B4）：list 排序 pinned DESC 优先。
    pub pinned: bool,
    pub mtime_ms: i64,
    pub size: usize,
    pub content_hash: String,
    pub content: Option<Vec<u8>>,
    /// 硬删墓碑标记（B4）：notes 行已被 ?hard=1 真删时为 true（合成最小墓碑，
    /// 恒 deleted=true、无正文）；软删墓碑与正常行恒 false。客户端收到
    /// purged=true 应本地真删（含版本缓存），不可再恢复。
    pub purged: bool,
}

/// 一篇笔记的当前态（console 读路径；同步增量走 SyncChange）。
/// 列表行不带正文（content=None）；单篇与冲突对照带全量正文。
/// 墓碑行同样保留正文（供回收站恢复），但 size/content_hash 对外报 0/空。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteRow {
    pub id: String,
    pub rev: i64,
    pub deleted: bool,
    pub title: String,
    /// 存储形态：JSON 文本（历史即 serde_json::to_string(Vec<String>)）。
    /// 对外下发前一律经 tags_array 归一为数组。
    pub tags: String,
    /// 文件夹路径（B4，'' = 根）。
    pub folder: String,
    /// 置顶（B4）。
    pub pinned: bool,
    pub mtime_ms: i64,
    pub size: usize,
    pub content_hash: String,
    pub content: Option<Vec<u8>>,
    pub updated_by: String,
    pub updated_at: i64,
}

/// 一次成功写之前的旧态快照（B4，note_versions 表）。正文统一落 blobs
/// （body_blob_sha；空正文为 ''），列表不带正文，单版经 note_version_get 物化。
/// pinned 不入快照：restore 保留笔记当前置顶态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteVersion {
    pub note_id: String,
    pub rev: i64,
    pub title: String,
    /// JSON 文本，下发前经 tags_array 归一。
    pub tags: String,
    pub folder: String,
    pub content_hash: String,
    pub body_blob_sha: String,
    pub created_at: i64,
    pub content: Option<Vec<u8>>,
}

/// 信箱投递的失败原因（R5）。hub 层按 `error_code` 回 Error 帧。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MailError {
    /// 目标实例未在预置表（fail-closed，无自动注册）。
    UnknownTarget,
    /// 目标的未 ack 信件已达容量上限。
    Full,
    /// payload 序列化后超限（信箱只放通知/引用，大件走 blob）。
    PayloadTooLarge,
    Db(String),
}

impl MailError {
    /// Error 帧的 code 字段（docs/19 §4 的错误码风格）。
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::UnknownTarget => "unknown_target",
            Self::Full => "mail_full",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Db(_) => "mail_db_error",
        }
    }
}

/// 信箱里的一封存量信（mail_unacked 的行；hub 层转 protocol::MailItem）。
/// 读路径直接复用 protocol::MailItem（同 DeviceInfo 先例），字段见 protocol.rs。
/// 信箱容量：每个目标实例最多同时挂多少封未 ack 信。满则拒收（mail_full）——
/// 语义是「收件方欠账太多」，压回发送方，而不是让服务端无限垫账。
pub const MAILBOX_CAP: usize = 200;
/// 单封 payload 的序列化长度上限；大件走 R4 blob，信箱只放通知/引用。
pub const MAIL_PAYLOAD_MAX: usize = 64 * 1024;

/// 凭据前缀 + 掩码：让运维在两台机器的凭据列表里一眼认出同一枚。
pub fn credential_hint(plain: &str) -> String {
    let head: String = plain.chars().take(6).collect();
    let tail: String = plain
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// 当前 Unix 秒。控制台层算 24h 窗口时要和库里 `at` 用同一口径，
/// 所以它必须是模块级的自由函数，而不是挂在 `Db` 上的静态方法。
pub fn unix_now() -> i64 {
    now()
}

/// tags 存储（JSON 文本）归一为字符串数组——同步下发与 console 读取的单一权威形态。
/// 历史存储即 `serde_json::to_string(Vec<String>)`；解析失败回空数组，
/// 与 PC 端 remote_tags 的容错一致（src-tauri/src/sync/remote.rs）。
pub fn tags_array(raw: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        // 双重编码的旧形态：JSON 字符串里再包一层 JSON 数组。
        Ok(serde_json::Value::String(inner)) => {
            serde_json::from_str::<Vec<String>>(&inner).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// LIKE 通配符转义：q/tag 是用户输入，`% _ \` 入模式前先转义（配 ESCAPE '\'）。
fn like_escape(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub struct Db {
    conn: Mutex<Connection>,
}

/// 建表/迁移。`user_version` 单调推进；本函数幂等。
const MIGRATIONS: &[&str] = &[
    // v1：实例、设备（服务器级，不绑实例——docs/19 v5.3）、配对码、审计。
    "CREATE TABLE instances (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        token_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER NOT NULL
    );
    CREATE TABLE devices (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        token_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        last_seen_at INTEGER NOT NULL,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE pair_codes (
        code_hash TEXT PRIMARY KEY,
        issued_via TEXT NOT NULL,
        expires_at INTEGER NOT NULL,
        used_at INTEGER
    );
    CREATE TABLE audit (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        at INTEGER NOT NULL,
        instance_id TEXT,
        device_id TEXT,
        event TEXT NOT NULL,
        detail_json TEXT
    );
    CREATE INDEX idx_devices_token ON devices(token_hash);",
    // v2：管理面用户与会话（/console）。密码 argon2id 哈希；会话 token 只存哈希。
    "CREATE TABLE users (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        password_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE sessions (
        token_hash TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        last_seen_at INTEGER NOT NULL,
        last_ip TEXT
    );
    CREATE INDEX idx_sessions_user ON sessions(user_id);",
    // v3：控制台数据面（docs/20 §4）。设备补来源/凭据元数据，审计可查询，
    // 流量按小时桶落库——概览的「24h」和设备行的「占配额」都从这里来。
    "ALTER TABLE devices ADD COLUMN last_ip TEXT;
    ALTER TABLE devices ADD COLUMN credential_issued_at INTEGER;
    ALTER TABLE devices ADD COLUMN credential_expires_at INTEGER;
    ALTER TABLE devices ADD COLUMN credential_hint TEXT;
    ALTER TABLE pair_codes ADD COLUMN device_id TEXT;
    CREATE INDEX idx_audit_at ON audit(at DESC);
    CREATE TABLE metrics_hourly (
        bucket INTEGER NOT NULL,
        instance_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        class TEXT NOT NULL,
        bytes INTEGER NOT NULL DEFAULT 0,
        rejected INTEGER NOT NULL DEFAULT 0,
        shed INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (bucket, instance_id, device_id, class)
    );
    CREATE INDEX idx_metrics_device ON metrics_hourly(device_id, bucket);
    CREATE INDEX idx_metrics_bucket ON metrics_hourly(bucket);",
    // v4：共享数据面（R4，docs/19 §7 最小落地）。notes/kv 为正文与键值（CAS 走 rev），
    // change_log 只存元数据（cursor 单调，客户端增量拉取），blobs 为 sha256 内容寻址的
    // 大件仓（≤ SYNC_INLINE_MAX 的正文随增量内联，超出在此取）。
    "CREATE TABLE notes (
        id TEXT PRIMARY KEY,
        rev INTEGER NOT NULL,
        deleted INTEGER NOT NULL DEFAULT 0,
        title TEXT NOT NULL DEFAULT '',
        tags TEXT NOT NULL DEFAULT '[]',
        mtime_ms INTEGER NOT NULL DEFAULT 0,
        size INTEGER NOT NULL DEFAULT 0,
        content_hash TEXT NOT NULL DEFAULT '',
        content BLOB,
        updated_by TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX idx_notes_list ON notes(deleted, mtime_ms DESC);
    CREATE TABLE kv (
        namespace TEXT NOT NULL,
        key TEXT NOT NULL,
        rev INTEGER NOT NULL,
        deleted INTEGER NOT NULL DEFAULT 0,
        value BLOB,
        updated_by TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (namespace, key)
    );
    CREATE TABLE change_log (
        cursor INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL,
        namespace TEXT NOT NULL DEFAULT '',
        key TEXT NOT NULL DEFAULT '',
        rev INTEGER NOT NULL,
        deleted INTEGER NOT NULL DEFAULT 0,
        updated_by TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX idx_change_log_key ON change_log(namespace, key, rev);
    CREATE TABLE blobs (
        sha256 TEXT PRIMARY KEY,
        size INTEGER NOT NULL,
        content BLOB NOT NULL,
        created_at INTEGER NOT NULL
    );",
    // v5：PC↔PC 信箱（R5，pc-analysis Q3）。outbox 持久化投递：delivered_at 记最近一次
    // 投递时间（boxed/push 发出即算），acked_at 为客户端对账确认；at-least-once 的
    // 重投判据只有 acked_at IS NULL——已投未 ack 的断线后会随下次上线再 boxed。
    "CREATE TABLE outbox (
        id TEXT PRIMARY KEY,
        from_instance TEXT NOT NULL,
        to_instance TEXT NOT NULL,
        kind TEXT NOT NULL,
        payload TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        delivered_at INTEGER,
        acked_at INTEGER
    );
    CREATE INDEX idx_outbox_target ON outbox(to_instance, acked_at);",
    // v6：实例 token TTL（B3 任务4）。可选列，NULL = 不过期——存量实例向后兼容，
    // 只有显式轮换时带 --ttl-days / console 设 TTL 才写入过期时刻。
    "ALTER TABLE instances ADD COLUMN expires_at INTEGER;",
    // v7：笔记文件夹/置顶 + 历史快照（B4）。folder '' = 根，'/' 分层子文件夹；
    // pinned 参与 list 排序（pinned DESC, mtime DESC）。note_versions 在每次
    // note_put 成功前快照旧态，每篇保留最近 NOTE_VERSIONS_MAX 版；正文统一落
    // blobs（body_blob_sha），快照行本身不存正文。
    "ALTER TABLE notes ADD COLUMN folder TEXT NOT NULL DEFAULT '';
     ALTER TABLE notes ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
     CREATE TABLE note_versions (
         note_id TEXT NOT NULL,
         rev INTEGER NOT NULL,
         title TEXT NOT NULL DEFAULT '',
         tags TEXT NOT NULL DEFAULT '[]',
         folder TEXT NOT NULL DEFAULT '',
         content_hash TEXT NOT NULL DEFAULT '',
         body_blob_sha TEXT NOT NULL DEFAULT '',
         created_at INTEGER NOT NULL,
         PRIMARY KEY (note_id, rev)
     );",
];

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Db {
    /// 打开（或创建）磁盘库。
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        Self::init(conn)
    }

    /// 内存库（测试）。
    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(|e| e.to_string())?)
    }

    fn init(conn: Connection) -> Result<Self, String> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| e.to_string())?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        for (index, script) in MIGRATIONS.iter().enumerate() {
            let target = (index + 1) as i64;
            if version < target {
                conn.execute_batch(script)
                    .map_err(|e| format!("迁移 {target} 失败：{e}"))?;
                conn.pragma_update(None, "user_version", target)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("db 锁中毒")
    }

    // ---- 实例 ----

    /// 预置一个实例（fail-closed：表只能由 admin CLI 建档，docs/19 §6.3）。
    /// 返回明文 token——只在此刻可见，库中落哈希。
    pub fn add_instance(&self, id: &str, name: &str) -> Result<String, String> {
        let token = crypto::random_hex(32);
        let hash = crypto::sha256_hex(token.as_bytes());
        let now = now();
        self.lock()
            .execute(
                "INSERT INTO instances (id, name, token_hash, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id, name, hash, now],
            )
            .map_err(|e| format!("实例已存在或写入失败：{e}"))?;
        self.audit(
            "instance.add",
            Some(id),
            None,
            &format!("{{\"name\":\"{name}\"}}"),
        );
        Ok(token)
    }

    pub fn instances(&self) -> Vec<InstanceRow> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, name, token_hash, created_at, last_seen_at, expires_at FROM instances ORDER BY created_at")
            .expect("列清单固定");
        let rows = stmt
            .query_map([], |row| {
                Ok(InstanceRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    token_hash: row.get(2)?,
                    created_at: row.get(3)?,
                    last_seen_at: row.get(4)?,
                    expires_at: row.get(5)?,
                })
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 校验实例凭据（常数时间比对哈希）；token 过期即拒（v6 TTL）。
    pub fn instance_auth(&self, id: &str, token: &str) -> bool {
        let hash = crypto::sha256_hex(token.as_bytes());
        let conn = self.lock();
        let stored: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT token_hash, expires_at FROM instances WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .expect("列清单固定");
        drop(conn);
        stored.is_some_and(|(stored, expires_at)| {
            expires_at.is_none_or(|at| at > now()) && constant_time_eq(&stored, &hash)
        })
    }

    /// 轮换实例 token，返回新明文。`ttl_secs`：Some(n) = n 秒后过期，None = 不过期。
    pub fn rotate_instance_token(&self, id: &str, ttl_secs: Option<i64>) -> Result<String, String> {
        let token = crypto::random_hex(32);
        let hash = crypto::sha256_hex(token.as_bytes());
        let expires_at = ttl_secs.map(|secs| now() + secs);
        let changed = self
            .lock()
            .execute(
                "UPDATE instances SET token_hash = ?2, expires_at = ?3 WHERE id = ?1",
                params![id, hash, expires_at],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("实例 {id} 不存在"));
        }
        let detail = match expires_at {
            Some(at) => format!("{{\"expiresAt\":{at}}}"),
            None => "{}".into(),
        };
        self.audit("instance.rotate", Some(id), None, &detail);
        Ok(token)
    }

    pub fn touch_instance(&self, id: &str) {
        let _ = self.lock().execute(
            "UPDATE instances SET last_seen_at = ?2 WHERE id = ?1",
            params![id, now()],
        );
    }

    // ---- 设备（服务器级，docs/19 v5.3）----

    pub fn add_device(&self, id: &str, name: &str, plain_token: &str) -> Result<(), String> {
        let hash = crypto::sha256_hex(plain_token.as_bytes());
        let issued = now();
        self.lock()
            .execute(
                "INSERT INTO devices (id, name, token_hash, created_at, last_seen_at, \
                 credential_issued_at, credential_expires_at, credential_hint) \
                 VALUES (?1, ?2, ?3, ?4, ?4, ?4, ?5, ?6)",
                params![
                    id,
                    name,
                    hash,
                    issued,
                    issued + DEVICE_CREDENTIAL_TTL,
                    credential_hint(plain_token)
                ],
            )
            .map_err(|e| format!("设备写入失败：{e}"))?;
        Ok(())
    }

    /// 手工导入既有设备（agent 一次性操作，docs/19 §12.5）：token 若给出则保持不变。
    pub fn import_device(&self, name: &str, plain_token: Option<&str>) -> Result<String, String> {
        let token = plain_token
            .map(str::to_owned)
            .unwrap_or_else(|| crypto::random_hex(32));
        let id = format!("dev-{}", crypto::random_hex(6));
        self.add_device(&id, name, &token)?;
        self.audit("device.import", None, Some(&id), "{}");
        Ok(token)
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, name, created_at, last_seen_at, revoked FROM devices ORDER BY created_at")
            .expect("列清单固定");
        let rows = stmt
            .query_map([], |row| {
                Ok(DeviceInfo {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    last_seen_at: row.get(3)?,
                    revoked: row.get::<_, i64>(4)? != 0,
                })
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 凭 token 明文定位设备（边缘鉴权入口；常数时间比对哈希）。
    pub fn device_auth(&self, token: &str) -> Option<DeviceRow> {
        if token.is_empty() {
            return None;
        }
        let hash = crypto::sha256_hex(token.as_bytes());
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, name, token_hash, created_at, last_seen_at, revoked, last_ip, \
                 credential_issued_at, credential_expires_at, credential_hint \
                 FROM devices WHERE token_hash = ?1",
                params![hash],
                |row| {
                    Ok(DeviceRow {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        token_hash: row.get(2)?,
                        created_at: row.get(3)?,
                        last_seen_at: row.get(4)?,
                        revoked: row.get::<_, i64>(5)? != 0,
                        last_ip: row.get(6)?,
                        credential_issued_at: row.get(7)?,
                        credential_expires_at: row.get(8)?,
                        credential_hint: row.get(9)?,
                    })
                },
            )
            .optional()
            .expect("列清单固定");
        row.filter(|device| !device.revoked)
    }

    /// 控制台用的完整设备行（含来源 IP 与凭据元数据）。
    pub fn device_rows(&self) -> Vec<DeviceRow> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, name, token_hash, created_at, last_seen_at, revoked, last_ip, \
                 credential_issued_at, credential_expires_at, credential_hint \
                 FROM devices ORDER BY created_at",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map([], |row| {
                Ok(DeviceRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    token_hash: row.get(2)?,
                    created_at: row.get(3)?,
                    last_seen_at: row.get(4)?,
                    revoked: row.get::<_, i64>(5)? != 0,
                    last_ip: row.get(6)?,
                    credential_issued_at: row.get(7)?,
                    credential_expires_at: row.get(8)?,
                    credential_hint: row.get(9)?,
                })
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 吊销单台设备。`via` 记进审计 detail，而不是让调用方再补一条
    /// `device.console_revoke`——一个动作两条事件，审计列表读起来像出了两次事。
    pub fn revoke_device(&self, id: &str, via: &str) -> Result<(), String> {
        let changed = self
            .lock()
            .execute("UPDATE devices SET revoked = 1 WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("设备 {id} 不存在"));
        }
        self.audit(
            "device.revoke",
            None,
            Some(id),
            &format!("{{\"via\":\"{via}\"}}"),
        );
        Ok(())
    }

    pub fn touch_device(&self, id: &str) {
        let _ = self.lock().execute(
            "UPDATE devices SET last_seen_at = ?2 WHERE id = ?1",
            params![id, now()],
        );
    }

    /// 记录来源 IP。IP 没变就不写：这是反代热路径（每个请求都会走到），
    /// 「无变化 UPDATE」在 WAL 下也要写一页，收益却只有一处展示。
    pub fn touch_device_from(&self, id: &str, ip: &str) {
        let _ = self.lock().execute(
            "UPDATE devices SET last_ip = ?2 WHERE id = ?1 AND (last_ip IS NULL OR last_ip <> ?2)",
            params![id, ip],
        );
    }

    /// 撤销吊销。
    ///
    /// 铁律（docs/20 §4.4/§4.10）：吊销只翻 `revoked` 标志位，**绝不**在这里
    /// 轮换 token——一旦凭据被换掉，「撤销」在实现上就不成立了。这里的
    /// 恢复也只是把标志位清回去，被吊销设备的下一次请求即重新生效。
    /// 设备改名（治理页）。只动名字，凭据/会话不受影响。
    pub fn rename_device(&self, id: &str, name: &str) -> Result<(), String> {
        let changed = self
            .lock()
            .execute(
                "UPDATE devices SET name = ?2 WHERE id = ?1",
                params![id, name],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("设备 {id} 不存在"));
        }
        Ok(())
    }

    pub fn restore_device(&self, id: &str) -> Result<(), String> {
        let changed = self
            .lock()
            .execute(
                "UPDATE devices SET revoked = 0 WHERE id = ?1 AND revoked = 1",
                params![id],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("设备 {id} 不存在或未被吊销"));
        }
        self.audit("device.restore", None, Some(id), "{}");
        Ok(())
    }

    /// 批量吊销（控制台「吊销全部」，不可逆）。
    pub fn revoke_all_devices(&self) -> Result<usize, String> {
        let changed = self
            .lock()
            .execute("UPDATE devices SET revoked = 1 WHERE revoked = 0", [])
            .map_err(|e| e.to_string())?;
        self.audit("device.revoke_all", None, None, "{}");
        Ok(changed)
    }

    /// 轮换设备凭据，返回明文（只此一次可见；库中仍只存哈希）。
    pub fn rotate_device_token(&self, id: &str) -> Result<(String, i64, i64), String> {
        let token = format!("dv_{}", crypto::random_hex(32));
        let issued = now();
        let expires = issued + DEVICE_CREDENTIAL_TTL;
        let changed = self
            .lock()
            .execute(
                "UPDATE devices SET token_hash = ?2, credential_issued_at = ?3, \
                 credential_expires_at = ?4, credential_hint = ?5 WHERE id = ?1",
                params![
                    id,
                    crypto::sha256_hex(token.as_bytes()),
                    issued,
                    expires,
                    credential_hint(&token)
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("设备 {id} 不存在"));
        }
        self.audit("device.rotate", None, Some(id), "{}");
        Ok((token, issued, expires))
    }

    // ---- 计量（小时桶；docs/20 §4.3） ----

    /// 批量写桶。单事务，避免每条一次 fsync。
    pub fn flush_metrics(&self, rows: &[MetricRow]) -> Result<usize, String> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO metrics_hourly (bucket, instance_id, device_id, class, bytes, rejected, shed) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT(bucket, instance_id, device_id, class) DO UPDATE SET \
                       bytes = bytes + excluded.bytes, \
                       rejected = rejected + excluded.rejected, \
                       shed = shed + excluded.shed",
                )
                .expect("语句固定");
            for row in rows {
                stmt.execute(params![
                    row.bucket,
                    row.instance_id,
                    row.device_id,
                    row.class,
                    row.bytes as i64,
                    row.rejected as i64,
                    row.shed as i64,
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(rows.len())
    }

    /// 某设备 24h 的小时桶字节数（老→新，(bucket, bytes) 升序）。
    pub fn device_traffic_24h(&self, device_id: &str, since_bucket: i64) -> Vec<(i64, i64)> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT bucket, SUM(bytes) FROM metrics_hourly \
                 WHERE device_id = ?1 AND bucket >= ?2 GROUP BY bucket ORDER BY bucket",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map(params![device_id, since_bucket], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 全站最近 N 个小时桶的（交互, 页面/批量）字节，按桶升序。
    pub fn traffic_buckets(&self, since_bucket: i64) -> Vec<(i64, i64, i64)> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT bucket, \
                   SUM(CASE WHEN class = 'interactive' THEN bytes ELSE 0 END), \
                   SUM(CASE WHEN class != 'interactive' THEN bytes ELSE 0 END) \
                 FROM metrics_hourly WHERE bucket >= ?1 GROUP BY bucket ORDER BY bucket",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map(params![since_bucket], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 24h 限流次数：(总计, 其中交互)。
    pub fn throttle_24h(&self, since_bucket: i64) -> (i64, i64) {
        let conn = self.lock();
        conn.query_row(
            "SELECT SUM(rejected + shed), \
             SUM(CASE WHEN class = 'interactive' THEN rejected + shed ELSE 0 END) \
             FROM metrics_hourly WHERE bucket >= ?1",
            params![since_bucket],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .map(|(total, interactive)| (total.max(0), interactive.max(0)))
        .unwrap_or((0, 0))
    }

    /// 某实例最近 1 小时的字节数（概览「流量 · 1h」列）。
    pub fn instance_bytes_1h(&self, instance_id: &str, since_bucket: i64) -> i64 {
        let conn = self.lock();
        conn.query_row(
            "SELECT SUM(bytes) FROM metrics_hourly WHERE instance_id = ?1 AND bucket >= ?2",
            params![instance_id, since_bucket],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
        .unwrap_or(0)
    }

    /// 每台设备的 24h 合计（设备页「占配额」的分母与分子）。
    pub fn device_bytes_24h(&self, since_bucket: i64) -> std::collections::HashMap<String, i64> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT device_id, SUM(bytes) FROM metrics_hourly \
                 WHERE bucket >= ?1 GROUP BY device_id",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map(params![since_bucket], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    // ---- 配对码 ----

    /// 按明文码查状态。已用的码回填 `device_id`，所以这里能给出设备名——
    /// 状态机的终态要让操作者看见「配对成了哪台设备」。
    pub fn pair_state(&self, code: &str) -> PairState {
        let hash = crypto::sha256_hex(code.as_bytes());
        let conn = self.lock();
        let row: Option<(Option<i64>, i64, Option<String>)> = conn
            .query_row(
                "SELECT p.used_at, p.expires_at, p.device_id FROM pair_codes p \
                 WHERE p.code_hash = ?1",
                params![hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .expect("列清单固定");
        let Some((used_at, expires_at, device_id)) = row else {
            return PairState::Unknown;
        };
        if used_at.is_some() {
            let name = device_id.and_then(|id| {
                conn.query_row(
                    "SELECT name FROM devices WHERE id = ?1",
                    params![id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten()
            });
            return PairState::Used { device_name: name };
        }
        if expires_at < now() {
            return PairState::Expired;
        }
        PairState::Pending { expires_at }
    }

    /// 兑换成功后把新建的设备 id 回填到码上（状态机终态要能显示设备名）。
    pub fn bind_pair_device(&self, code: &str, device_id: &str) {
        let hash = crypto::sha256_hex(code.as_bytes());
        let _ = self.lock().execute(
            "UPDATE pair_codes SET device_id = ?2 WHERE code_hash = ?1",
            params![hash, device_id],
        );
    }

    /// 上架一个一次性配对码；返回明文码（5 分钟时效）。
    /// 6 字节 = 48 bit（控制台/千寻发码后手机扫码为主路径，手输也可接受；
    /// 配合 submit 限流 5 次/15min，在线爆破不可行）。
    pub fn create_pair_code(&self, issued_via: &str) -> Result<(String, i64), String> {
        let code = crypto::random_hex(6).to_uppercase();
        let hash = crypto::sha256_hex(code.as_bytes());
        let expires = now() + 300;
        self.lock()
            .execute(
                "INSERT INTO pair_codes (code_hash, issued_via, expires_at) VALUES (?1, ?2, ?3)",
                params![hash, issued_via, expires],
            )
            .map_err(|e| e.to_string())?;
        self.audit(
            "pair.create",
            None,
            None,
            &format!("{{\"via\":\"{issued_via}\"}}"),
        );
        Ok((code, expires))
    }

    /// 原子兑换：未用且未过期才成功，并立刻标记已用（一次性语义）。
    pub fn redeem_pair_code(&self, code: &str) -> Result<&'static str, &'static str> {
        let hash = crypto::sha256_hex(code.as_bytes());
        let conn = self.lock();
        let row: Option<(Option<i64>, i64)> = conn
            .query_row(
                "SELECT used_at, expires_at FROM pair_codes WHERE code_hash = ?1",
                params![hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .expect("列清单固定");
        let Some((used_at, expires_at)) = row else {
            return Err("unknown");
        };
        if used_at.is_some() {
            return Err("used");
        }
        if expires_at < now() {
            return Err("expired");
        }
        // 标记已用必须仍是「未用」——并发复兑只有一方成功。
        let used = conn
            .execute(
                "UPDATE pair_codes SET used_at = ?2 WHERE code_hash = ?1 AND used_at IS NULL",
                params![hash, now()],
            )
            .expect("列清单固定");
        if used == 1 {
            Ok("ok")
        } else {
            Err("used")
        }
    }

    // ---- 同步（R4 共享数据面：notes/kv CAS 写 + cursor 增量 + sha256 blob）----

    /// 笔记 CAS 写：base_rev 必须等于服务端当前 rev（新建传 0）。命中则 rev+1 并追加一条
    /// change_log；正文超过 SYNC_INLINE_MAX 时镜像进 blobs（增量里只给 content_hash）。
    /// 删除为墓碑：保留 title/tags/mtime 供列表展示；正文留在行内供回收站恢复，
    /// 但对外报 size=0/content_hash=''，同步增量对 deleted 行恒不下发正文（协议不变）。
    /// B4：成功写之前把旧态快照进 note_versions（每篇保留最近 NOTE_VERSIONS_MAX 版），
    /// folder/pinned 随写更新（墓碑 UPDATE 不动二者，供恢复沿用）。
    #[allow(clippy::too_many_arguments)]
    pub fn note_put(
        &self,
        id: &str,
        base_rev: i64,
        title: &str,
        tags_json: &str,
        folder: &str,
        pinned: bool,
        body: &[u8],
        deleted: bool,
        mtime_ms: Option<i64>,
        updated_by: &str,
    ) -> Result<SyncWrite, String> {
        // blob 镜像必须延后到 conn 守卫 drop 之后执行：blob_put 内部会再拿同一把
        // std Mutex（不可重入），守卫存活时调用=同线程二次加锁，永久死锁
        // （实测 BUG-1：notes PUT body>256KiB → 整进程 hang）。
        let mut blob_mirror: Option<(String, &[u8])> = None;
        let conn = self.lock();
        let current: Option<(i64, i64, String)> = conn
            .query_row(
                "SELECT rev, updated_at, content_hash FROM notes WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let (cur_rev, cur_at, cur_hash) = current.unwrap_or((0, 0, String::new()));
        if cur_rev != base_rev {
            return Ok(SyncWrite::Conflict {
                rev: cur_rev,
                updated_at: cur_at,
                content_hash: cur_hash,
            });
        }
        let rev = cur_rev + 1;
        let at = now();
        let mtime = mtime_ms.unwrap_or(at * 1000);
        if cur_rev > 0 {
            // 快照旧态（B4）。正文统一落 blobs：同一 conn 直接 INSERT OR IGNORE，
            // ⛔ 不可调 self.blob_put（BUG-1 同款重锁死锁）。墓碑行 content_hash
            // 对外是 ''，快照记真实正文哈希，restore 才能校验/物化。
            let old: Option<NoteSnapshotRow> = conn
                .query_row(
                    "SELECT title, tags, folder, content_hash, content FROM notes WHERE id = ?1",
                    params![id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some((old_title, old_tags, old_folder, old_hash, old_body)) = old {
                let (snap_hash, blob_sha) = match old_body {
                    Some(bytes) if !bytes.is_empty() => {
                        let sha = crypto::sha256_hex(&bytes);
                        conn.execute(
                            "INSERT OR IGNORE INTO blobs (sha256, size, content, created_at)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![sha, bytes.len() as i64, bytes, at],
                        )
                        .map_err(|e| e.to_string())?;
                        (sha.clone(), sha)
                    }
                    _ => (old_hash, String::new()),
                };
                conn.execute(
                    "INSERT OR IGNORE INTO note_versions
                     (note_id, rev, title, tags, folder, content_hash, body_blob_sha, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![id, cur_rev, old_title, old_tags, old_folder, snap_hash, blob_sha, at],
                )
                .map_err(|e| e.to_string())?;
                conn.execute(
                    "DELETE FROM note_versions WHERE note_id = ?1 AND rev NOT IN
                     (SELECT rev FROM note_versions WHERE note_id = ?1
                      ORDER BY rev DESC LIMIT ?2)",
                    params![id, NOTE_VERSIONS_MAX],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        if deleted {
            if cur_rev == 0 {
                // 从未见过的键直接带墓碑落库（客户端删除本地新建的笔记），否则
                // UPDATE 打空会让 change_log 留下解析不到正文的悬推行。
                conn.execute(
                    "INSERT INTO notes (id, rev, deleted, title, tags, folder, pinned, mtime_ms,
                     size, content_hash, content, updated_by, updated_at)
                     VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, 0, '', NULL, ?8, ?9)",
                    params![
                        id,
                        rev,
                        title,
                        tags_json,
                        folder,
                        i64::from(pinned),
                        mtime,
                        updated_by,
                        at
                    ],
                )
                .map_err(|e| e.to_string())?;
            } else {
                // 正文不清空（B1 回收站）：restore 要能带回 body。同步协议零变化——
                // sync_changes 对 deleted 行恒 inline=None，size/hash 仍报 0/空。
                conn.execute(
                    "UPDATE notes SET rev = ?2, deleted = 1, size = 0, content_hash = '',
                     updated_by = ?3, updated_at = ?4 WHERE id = ?1",
                    params![id, rev, updated_by, at],
                )
                .map_err(|e| e.to_string())?;
            }
        } else {
            let hash = crypto::sha256_hex(body);
            conn.execute(
                "INSERT INTO notes (id, rev, deleted, title, tags, folder, pinned, mtime_ms, size,
                 content_hash, content, updated_by, updated_at)
                 VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(id) DO UPDATE SET rev = excluded.rev, deleted = 0, title = excluded.title,
                 tags = excluded.tags, folder = excluded.folder, pinned = excluded.pinned,
                 mtime_ms = excluded.mtime_ms, size = excluded.size,
                 content_hash = excluded.content_hash, content = excluded.content,
                 updated_by = excluded.updated_by, updated_at = excluded.updated_at",
                params![
                    id,
                    rev,
                    title,
                    tags_json,
                    folder,
                    i64::from(pinned),
                    mtime,
                    body.len() as i64,
                    hash,
                    body,
                    updated_by,
                    at
                ],
            )
            .map_err(|e| e.to_string())?;
            if body.len() > SYNC_INLINE_MAX {
                blob_mirror = Some((hash, body));
            }
        }
        conn.execute(
            "INSERT INTO change_log (kind, namespace, key, rev, deleted, updated_by, updated_at)
             VALUES ('note', '', ?1, ?2, ?3, ?4, ?5)",
            params![id, rev, i64::from(deleted), updated_by, at],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        if let Some((hash, body)) = blob_mirror {
            self.blob_put(&hash, body)?;
        }
        Ok(SyncWrite::Applied {
            rev,
            updated_at: at,
        })
    }

    /// 读单篇笔记当前态（console GET / 409 冲突对照全文）；不存在返回 None。
    pub fn note_get(&self, id: &str) -> Result<Option<NoteRow>, String> {
        let row = self
            .lock()
            .query_row(
                "SELECT id, rev, deleted, title, tags, folder, pinned, mtime_ms, size, content_hash,
                 content, updated_by, updated_at FROM notes WHERE id = ?1",
                params![id],
                |row| {
                    Ok(NoteRow {
                        id: row.get(0)?,
                        rev: row.get(1)?,
                        deleted: row.get::<_, i64>(2)? != 0,
                        title: row.get(3)?,
                        tags: row.get(4)?,
                        folder: row.get(5)?,
                        pinned: row.get::<_, i64>(6)? != 0,
                        mtime_ms: row.get(7)?,
                        size: row.get::<_, i64>(8)?.max(0) as usize,
                        content_hash: row.get(9)?,
                        content: row.get(10)?,
                        updated_by: row.get(11)?,
                        updated_at: row.get(12)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row)
    }

    /// 笔记列表（console 与设备面共用）：q 对 title+正文走 SQLite LIKE 全文搜，
    /// tag 精确匹配，folder 前缀过滤（含子文件夹，'' = 不过滤），include_deleted
    /// 含墓碑。列表行不带正文；排序 pinned DESC, mtime DESC（B4 置顶优先）。
    pub fn note_list(
        &self,
        q: &str,
        tag: &str,
        folder: &str,
        include_deleted: bool,
        limit: u32,
    ) -> Result<Vec<NoteRow>, String> {
        let conn = self.lock();
        let q = q.trim();
        let q_pat = format!("%{}%", like_escape(q));
        // tag 预过滤用 JSON 转义后的片段（tags 列是 JSON 文本，引号/反斜杠已转义），
        // 命中后再在 Rust 侧精确匹配，避免子串误命中（tag "a" 不该命中 "ab"）。
        let tag_frag = serde_json::to_string(tag)
            .map(|json| json[1..json.len() - 1].to_owned())
            .unwrap_or_default();
        let tag_pat = format!("%{}%", like_escape(&tag_frag));
        // folder 前缀过滤：命中本层（folder = X）与子层（folder LIKE 'X/%'）。
        let folder = folder.trim().trim_end_matches('/');
        let folder_pat = format!("{}/%", like_escape(folder));
        let mut stmt = conn
            .prepare(
                "SELECT id, rev, deleted, title, tags, folder, pinned, mtime_ms, size,
                 content_hash, updated_by, updated_at FROM notes
                 WHERE (?1 = 1 OR deleted = 0)
                   AND (?2 = 0 OR title LIKE ?3 ESCAPE '\\'
                        OR CAST(content AS TEXT) LIKE ?3 ESCAPE '\\')
                   AND (?4 = 0 OR tags LIKE ?5 ESCAPE '\\')
                   AND (?6 = 0 OR folder = ?7 OR folder LIKE ?8 ESCAPE '\\')
                 ORDER BY pinned DESC, mtime_ms DESC, id LIMIT ?9",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    i64::from(include_deleted),
                    i64::from(!q.is_empty()),
                    q_pat,
                    i64::from(!tag.is_empty()),
                    tag_pat,
                    i64::from(!folder.is_empty()),
                    folder,
                    folder_pat,
                    limit
                ],
                |row| {
                    Ok(NoteRow {
                        id: row.get(0)?,
                        rev: row.get(1)?,
                        deleted: row.get::<_, i64>(2)? != 0,
                        title: row.get(3)?,
                        tags: row.get(4)?,
                        folder: row.get(5)?,
                        pinned: row.get::<_, i64>(6)? != 0,
                        mtime_ms: row.get(7)?,
                        size: row.get::<_, i64>(8)?.max(0) as usize,
                        content_hash: row.get(9)?,
                        content: None,
                        updated_by: row.get(10)?,
                        updated_at: row.get(11)?,
                    })
                },
            )
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let row = row.map_err(|e| e.to_string())?;
            if !tag.is_empty() && !tags_array(&row.tags).iter().any(|t| t == tag) {
                continue;
            }
            out.push(row);
        }
        Ok(out)
    }

    /// 现存文件夹路径全集（B4，列表响应 folders 字段 → 客户端建文件夹树）。
    /// DISTINCT 非空 folder，字典序；include_deleted 含墓碑的文件夹。
    pub fn note_folders(&self, include_deleted: bool) -> Result<Vec<String>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT folder FROM notes
                 WHERE (?1 = 1 OR deleted = 0) AND folder != '' ORDER BY folder",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![i64::from(include_deleted)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 历史快照列表（B4）：rev 降序，不带正文（单版经 note_version_get 物化）。
    pub fn note_versions(&self, id: &str) -> Result<Vec<NoteVersion>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT note_id, rev, title, tags, folder, content_hash, body_blob_sha, created_at
                 FROM note_versions WHERE note_id = ?1 ORDER BY rev DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![id], |row| {
                Ok(NoteVersion {
                    note_id: row.get(0)?,
                    rev: row.get(1)?,
                    title: row.get(2)?,
                    tags: row.get(3)?,
                    folder: row.get(4)?,
                    content_hash: row.get(5)?,
                    body_blob_sha: row.get(6)?,
                    created_at: row.get(7)?,
                    content: None,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// 单版快照全文（B4，版本对照/恢复）：正文从 blobs 物化；空正文快照
    /// （body_blob_sha=''）content=Some(空)。无此版返回 None。
    pub fn note_version_get(&self, id: &str, rev: i64) -> Result<Option<NoteVersion>, String> {
        let conn = self.lock();
        let mut ver = conn
            .query_row(
                "SELECT note_id, rev, title, tags, folder, content_hash, body_blob_sha, created_at
                 FROM note_versions WHERE note_id = ?1 AND rev = ?2",
                params![id, rev],
                |row| {
                    Ok(NoteVersion {
                        note_id: row.get(0)?,
                        rev: row.get(1)?,
                        title: row.get(2)?,
                        tags: row.get(3)?,
                        folder: row.get(4)?,
                        content_hash: row.get(5)?,
                        body_blob_sha: row.get(6)?,
                        created_at: row.get(7)?,
                        content: None,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(ver) = ver.as_mut() {
            ver.content = if ver.body_blob_sha.is_empty() {
                Some(Vec::new())
            } else {
                conn.query_row(
                    "SELECT content FROM blobs WHERE sha256 = ?1",
                    params![ver.body_blob_sha],
                    |row| row.get::<_, Vec<u8>>(0),
                )
                .optional()
                .map_err(|e| e.to_string())?
            };
        }
        Ok(ver)
    }

    /// 硬删（B4，?hard=1）：真删 notes 行 + 其全部快照 + 孤儿 blob 清理，并写
    /// change_log 墓碑（rev=cur+1，deleted=1）——sync_changes 对已不存在的行
    /// 合成 purged=true 最小墓碑下发，所有同步端本地真删。孤儿判定：候选 sha
    /// （当前正文哈希 + 各版 body_blob_sha）不再被任何 notes.content_hash、
    /// note_versions.body_blob_sha 或 kv 值哈希引用才删 blob 行。
    /// 返回 false = 无此笔记（HTTP 层 404，客户端按已删幂等处理）。
    pub fn note_hard_delete(&self, id: &str, updated_by: &str) -> Result<bool, String> {
        let conn = self.lock();
        let current: Option<(i64, String, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT rev, content_hash, content FROM notes WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((cur_rev, cur_hash, cur_body)) = current else {
            return Ok(false);
        };
        // 候选 sha：行内 content_hash（墓碑行为 ''，用正文实算补齐）+ 各版快照。
        let mut candidates: Vec<String> = Vec::new();
        if !cur_hash.is_empty() {
            candidates.push(cur_hash);
        }
        if let Some(bytes) = cur_body.filter(|b| !b.is_empty()) {
            let sha = crypto::sha256_hex(&bytes);
            if !candidates.contains(&sha) {
                candidates.push(sha);
            }
        }
        let mut stmt = conn
            .prepare("SELECT body_blob_sha FROM note_versions WHERE note_id = ?1")
            .map_err(|e| e.to_string())?;
        let version_shas = stmt
            .query_map(params![id], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        for sha in version_shas {
            let sha = sha.map_err(|e| e.to_string())?;
            if !sha.is_empty() && !candidates.contains(&sha) {
                candidates.push(sha);
            }
        }
        drop(stmt);
        conn.execute("DELETE FROM note_versions WHERE note_id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM notes WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        let at = now();
        conn.execute(
            "INSERT INTO change_log (kind, namespace, key, rev, deleted, updated_by, updated_at)
             VALUES ('note', '', ?1, ?2, 1, ?3, ?4)",
            params![id, cur_rev + 1, updated_by, at],
        )
        .map_err(|e| e.to_string())?;
        // 孤儿 blob 清理：其余笔记/快照/kv 值仍引用的 sha 保留。
        for sha in candidates {
            let used: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM notes WHERE content_hash = ?1)
                     OR EXISTS(SELECT 1 FROM note_versions WHERE body_blob_sha = ?1)",
                    params![sha],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|e| e.to_string())?
                != 0;
            if used {
                continue;
            }
            let mut kv_stmt = conn
                .prepare("SELECT value FROM kv WHERE value IS NOT NULL")
                .map_err(|e| e.to_string())?;
            let kv_values = kv_stmt
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .map_err(|e| e.to_string())?;
            let mut kv_used = false;
            for value in kv_values {
                let value = value.map_err(|e| e.to_string())?;
                if crypto::sha256_hex(&value) == sha {
                    kv_used = true;
                    break;
                }
            }
            drop(kv_stmt);
            if !kv_used {
                conn.execute("DELETE FROM blobs WHERE sha256 = ?1", params![sha])
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(true)
    }

    /// 键值 CAS 写：语义同 note_put；value=None + deleted=false 视为置 NULL（存空值），
    /// deleted=true 走墓碑（清 value）。值超过 SYNC_INLINE_MAX 时同样镜像进 blobs。
    pub fn kv_put(
        &self,
        namespace: &str,
        key: &str,
        base_rev: i64,
        value: Option<&[u8]>,
        deleted: bool,
        updated_by: &str,
    ) -> Result<SyncWrite, String> {
        let conn = self.lock();
        let current: Option<(i64, i64, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT rev, updated_at, value FROM kv WHERE namespace = ?1 AND key = ?2",
                params![namespace, key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let (cur_rev, cur_at, cur_value) = current.unwrap_or((0, 0, None));
        if cur_rev != base_rev {
            let cur_hash = cur_value
                .as_deref()
                .map(crypto::sha256_hex)
                .unwrap_or_default();
            return Ok(SyncWrite::Conflict {
                rev: cur_rev,
                updated_at: cur_at,
                content_hash: cur_hash,
            });
        }
        let rev = cur_rev + 1;
        let at = now();
        let stored: Option<&[u8]> = if deleted { None } else { value };
        // 同 note_put:blob 镜像延后到锁外(BUG-1 同款死锁)。
        let mut blob_mirror = stored
            .filter(|bytes| bytes.len() > SYNC_INLINE_MAX)
            .map(|bytes| (crypto::sha256_hex(bytes), bytes));
        conn.execute(
            "INSERT INTO kv (namespace, key, rev, deleted, value, updated_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(namespace, key) DO UPDATE SET rev = excluded.rev,
             deleted = excluded.deleted, value = excluded.value,
             updated_by = excluded.updated_by, updated_at = excluded.updated_at",
            params![
                namespace,
                key,
                rev,
                i64::from(deleted),
                stored,
                updated_by,
                at
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(bytes) = stored {
            if bytes.len() > SYNC_INLINE_MAX {
                blob_mirror = Some((crypto::sha256_hex(bytes), bytes));
            }
        }
        conn.execute(
            "INSERT INTO change_log (kind, namespace, key, rev, deleted, updated_by, updated_at)
             VALUES ('kv', ?1, ?2, ?3, ?4, ?5, ?6)",
            params![namespace, key, rev, i64::from(deleted), updated_by, at],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        if let Some((hash, bytes)) = blob_mirror {
            self.blob_put(&hash, bytes)?;
        }
        Ok(SyncWrite::Applied {
            rev,
            updated_at: at,
        })
    }

    /// 白名单内的存活 KV 行（console 只读浏览；墓碑不进列表）。
    pub fn kv_list(&self) -> Vec<KvEntry> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT namespace, key, rev, updated_by, updated_at, length(value) FROM kv \
                 WHERE deleted = 0 ORDER BY namespace, key",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map([], |row| {
                Ok(KvEntry {
                    namespace: row.get(0)?,
                    key: row.get(1)?,
                    rev: row.get(2)?,
                    updated_by: row.get(3)?,
                    updated_at: row.get(4)?,
                    size: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok)
            .filter(|entry| kv_namespace_allowed(&entry.namespace))
            .collect()
    }

    /// 读单键（含墓碑标记）；命名空间不在白名单 → None（fail-closed）。
    pub fn kv_get(&self, namespace: &str, key: &str) -> Option<KvValue> {
        if !kv_namespace_allowed(namespace) {
            return None;
        }
        let conn = self.lock();
        conn.query_row(
            "SELECT rev, deleted, value, updated_by, updated_at FROM kv \
             WHERE namespace = ?1 AND key = ?2",
            params![namespace, key],
            |row| {
                Ok(KvValue {
                    rev: row.get(0)?,
                    deleted: row.get::<_, i64>(1)? != 0,
                    value: row.get(2)?,
                    updated_by: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            },
        )
        .optional()
        .expect("列清单固定")
    }

    /// 增量拉取：cursor 之后至多 limit 条（cursor 单调递增，客户端持久化最后的 cursor）。
    /// 返回的是各行当前内容；若同一键后来又变更，后续 change 行会再次覆盖，按 cursor 顺序
    /// 重放即收敛（change_log 只存元数据，不存历史正文）。
    pub fn sync_changes(&self, after_cursor: i64, limit: u32) -> Result<Vec<SyncChange>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT cursor, kind, namespace, key, rev, deleted, updated_at FROM change_log
                 WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![after_cursor, limit], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)? != 0,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (cursor, kind, namespace, key, rev, deleted, updated_at) =
                row.map_err(|e| e.to_string())?;
            let (title, tags, folder, pinned, mtime_ms, size, content_hash, content, purged) =
                if kind == "note" {
                    let row = conn
                    .query_row(
                        "SELECT title, tags, folder, pinned, mtime_ms, size, content_hash, content
                         FROM notes WHERE id = ?1",
                        params![key],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, i64>(3)? != 0,
                                row.get::<_, i64>(4)?,
                                row.get::<_, i64>(5)?,
                                row.get::<_, String>(6)?,
                                row.get::<_, Option<Vec<u8>>>(7)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(|e| e.to_string())?;
                    match row {
                        Some(v) => (
                            v.0,
                            v.1,
                            v.2,
                            v.3,
                            v.4,
                            v.5.max(0) as usize,
                            v.6,
                            v.7,
                            false,
                        ),
                        None => {
                            // 硬删（B4）：notes 行已不存在。墓碑条目合成最小墓碑下发
                            // （purged=true，恒无正文），让所有同步端本地真删；历史
                            // 非墓碑条目跳过，避免把已硬删的笔记复活。
                            if !deleted {
                                continue;
                            }
                            (
                                String::new(),
                                "[]".to_string(),
                                String::new(),
                                false,
                                0,
                                0,
                                String::new(),
                                None,
                                true,
                            )
                        }
                    }
                } else {
                    let row = conn
                        .query_row(
                            "SELECT value FROM kv WHERE namespace = ?1 AND key = ?2",
                            params![namespace, key],
                            |row| row.get::<_, Option<Vec<u8>>>(0),
                        )
                        .optional()
                        .map_err(|e| e.to_string())?;
                    let value = match row {
                        Some(v) => v,
                        None => continue,
                    };
                    let hash = value.as_deref().map(crypto::sha256_hex).unwrap_or_default();
                    (
                        String::new(),
                        String::new(),
                        String::new(),
                        false,
                        0,
                        value.as_deref().map(<[u8]>::len).unwrap_or(0),
                        hash,
                        value,
                        false,
                    )
                };
            let inline = if deleted || size > SYNC_INLINE_MAX {
                None
            } else {
                content
            };
            out.push(SyncChange {
                cursor,
                kind,
                namespace,
                key,
                rev,
                deleted,
                updated_at,
                title,
                tags,
                folder,
                pinned,
                mtime_ms,
                size,
                content_hash,
                content: inline,
                purged,
            });
        }
        Ok(out)
    }

    /// 写入 blob（内容寻址）：sha256 必须与内容一致；同 hash 重复写幂等。
    pub fn blob_put(&self, sha256: &str, content: &[u8]) -> Result<(), String> {
        if crypto::sha256_hex(content) != sha256 {
            return Err("sha256 与内容不匹配".into());
        }
        self.lock()
            .execute(
                "INSERT OR IGNORE INTO blobs (sha256, size, content, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![sha256, content.len() as i64, content, now()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 取 blob 内容（按 sha256）；无此 hash 返回 None。
    pub fn blob_get(&self, sha256: &str) -> Result<Option<Vec<u8>>, String> {
        let row = self
            .lock()
            .query_row(
                "SELECT content FROM blobs WHERE sha256 = ?1",
                params![sha256],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(row)
    }

    // ---- 信箱（R5：PC↔PC 异步消息，pc-analysis Q3）----

    /// 投递一封信：payload 上限 → 目标存在性 → 容量 → 写入，全程同一把锁内
    /// 完成（单连接串行，天然原子——不会出现「刚过容量检查就被并发写爆」）。
    /// 返回服务端分配的信件 id（客户端 ack 的对账键）。
    pub fn mail_send(
        &self,
        from: &str,
        to: &str,
        kind: &str,
        payload: &str,
    ) -> Result<String, MailError> {
        if payload.len() > MAIL_PAYLOAD_MAX {
            return Err(MailError::PayloadTooLarge);
        }
        let conn = self.lock();
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM instances WHERE id = ?1",
                params![to],
                |row| row.get(0),
            )
            .map_err(|e| MailError::Db(e.to_string()))?;
        if exists == 0 {
            return Err(MailError::UnknownTarget);
        }
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE to_instance = ?1 AND acked_at IS NULL",
                params![to],
                |row| row.get(0),
            )
            .map_err(|e| MailError::Db(e.to_string()))?;
        if pending >= MAILBOX_CAP as i64 {
            return Err(MailError::Full);
        }
        let id = format!("m-{}", crypto::random_hex(8));
        conn.execute(
            "INSERT INTO outbox (id, from_instance, to_instance, kind, payload, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, from, to, kind, payload, now()],
        )
        .map_err(|e| MailError::Db(e.to_string()))?;
        Ok(id)
    }

    /// 目标的未 ack 存量信（上线 boxed 投递用）：按投递时间序，一次最多
    /// MAILBOX_CAP 封——容量上限兜住存量，清单本身不会失控。
    pub fn mail_unacked(&self, to: &str) -> Vec<crate::protocol::MailItem> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, from_instance, kind, payload, created_at FROM outbox \
                 WHERE to_instance = ?1 AND acked_at IS NULL \
                 ORDER BY created_at, id LIMIT ?2",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map(params![to, MAILBOX_CAP as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok)
            .map(|(id, from, kind, payload, created_at)| {
                // payload 只会由 mail_send 写入（hub 层序列化过的 JSON 文本），
                // 正常必然可解析；万一历史数据损坏，投 Null 而不是让整箱信卡死。
                let payload = serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null);
                crate::protocol::MailItem {
                    id,
                    from,
                    kind,
                    payload,
                    created_at,
                }
            })
            .collect()
    }

    /// 一批 id 的 IN 占位串（`?,?,…`）。调用方负责 clamp 批量（≤ MAILBOX_CAP）。
    fn in_placeholders(count: usize) -> String {
        vec!["?"; count.max(1)].join(",")
    }

    /// 标记已投递（boxed/push 发出即算）。at-least-once 的判据是 acked_at，
    /// delivered_at 只是观测字段——已投未 ack 的断线后照样重投。
    pub fn mail_mark_delivered(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let sql = format!(
            "UPDATE outbox SET delivered_at = ? WHERE id IN ({}) AND delivered_at IS NULL",
            Self::in_placeholders(ids.len())
        );
        let mut bound = vec![rusqlite::types::Value::Integer(now())];
        bound.extend(
            ids.iter()
                .map(|id| rusqlite::types::Value::Text(id.clone())),
        );
        let _ = self
            .lock()
            .execute(&sql, rusqlite::params_from_iter(bound.iter()));
    }

    /// 确认收到：只写 acked_at，返回本轮新确认的件数（幂等——重复 ack 不重复计数）。
    pub fn mail_ack(&self, ids: &[String]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let ids = &ids[..ids.len().min(MAILBOX_CAP)];
        let sql = format!(
            "UPDATE outbox SET acked_at = ? WHERE id IN ({}) AND acked_at IS NULL",
            Self::in_placeholders(ids.len())
        );
        let mut bound = vec![rusqlite::types::Value::Integer(now())];
        bound.extend(
            ids.iter()
                .map(|id| rusqlite::types::Value::Text(id.clone())),
        );
        self.lock()
            .execute(&sql, rusqlite::params_from_iter(bound.iter()))
            .unwrap_or(0)
    }

    /// 目标当前未 ack 信数（控制台/运维视图）。
    pub fn mail_count_unacked(&self, to: &str) -> i64 {
        self.lock()
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE to_instance = ?1 AND acked_at IS NULL",
                params![to],
                |row| row.get(0),
            )
            .unwrap_or(0)
    }

    /// Bearer 令牌 → 写入者标识（updated_by）：先查设备再查实例（实例 ≤ 预置数，无索引）。
    /// 命中实例顺带刷新 last_seen_at（与 WS hello 同效）。
    pub fn token_subject(&self, token: &str) -> Option<String> {
        let conn = self.lock();
        let hash = crypto::sha256_hex(token.as_bytes());
        let device: Option<String> = conn
            .query_row(
                "SELECT id FROM devices WHERE token_hash = ?1 AND revoked = 0",
                params![hash],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if device.is_some() {
            return device;
        }
        let instance: Option<String> = conn
            .query_row(
                "SELECT id FROM instances WHERE token_hash = ?1 \
                 AND (expires_at IS NULL OR expires_at > ?2)",
                params![hash, now()],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(id) = &instance {
            let _ = conn.execute(
                "UPDATE instances SET last_seen_at = ?2 WHERE id = ?1",
                params![id, now()],
            );
        }
        instance
    }

    // ---- 审计 ----

    pub fn audit(
        &self,
        event: &str,
        instance_id: Option<&str>,
        device_id: Option<&str>,
        detail_json: &str,
    ) {
        let _ = self.lock().execute(
            "INSERT INTO audit (at, instance_id, device_id, event, detail_json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now(), instance_id, device_id, event, detail_json],
        );
    }

    /// 审计查询：`kind` 按事件前缀过滤（login/pair/instance/device），
    /// `instance` 按实例精确过滤，`since`/`until` 是时间窗（unix 秒，闭开区间），
    /// `before_id` 是游标（比偏移量稳：翻页期间有新事件插入也不会错位或跳行）。
    pub fn audit_query(
        &self,
        kind: Option<&str>,
        instance: Option<&str>,
        since: Option<i64>,
        until: Option<i64>,
        before_id: Option<i64>,
        limit: usize,
    ) -> Vec<AuditRow> {
        let conn = self.lock();
        let kind = kind.filter(|value| !value.is_empty());
        let instance = instance.filter(|value| !value.is_empty());
        let sql = "SELECT id, at, instance_id, device_id, event, detail_json FROM audit \
                   WHERE (?1 IS NULL OR event LIKE ?1 || '%') \
                     AND (?2 IS NULL OR instance_id = ?2) \
                     AND (?3 IS NULL OR at >= ?3) \
                     AND (?4 IS NULL OR at < ?4) \
                     AND (?5 IS NULL OR id < ?5) \
                   ORDER BY id DESC LIMIT ?6";
        let pattern = kind.map(|value| format!("{value}%"));
        let mut stmt = conn.prepare(sql).expect("语句固定");
        let rows = stmt
            .query_map(
                params![pattern, instance, since, until, before_id, limit as i64],
                |row| {
                    Ok(AuditRow {
                        id: row.get(0)?,
                        at: row.get(1)?,
                        instance_id: row.get(2)?,
                        device_id: row.get(3)?,
                        event: row.get(4)?,
                        detail_json: row.get(5)?,
                    })
                },
            )
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 某事件自 since 起的条数（概览告警用：如 24h 内 instance.online = 重连次数）。
    pub fn audit_event_count(&self, event: &str, instance_id: Option<&str>, since: i64) -> i64 {
        let conn = self.lock();
        conn.query_row(
            "SELECT COUNT(*) FROM audit WHERE event = ?1 AND at >= ?2 \
             AND (?3 IS NULL OR instance_id = ?3)",
            params![event, since, instance_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    }

    // ---- 管理面用户与会话（/console）----

    /// 预置用户（fail-closed：无默认账号）。密码 argon2id 哈希后入库；
    /// 明文密码只在返回值里出现一次。
    pub fn add_user(&self, name: &str, password: &str) -> Result<String, String> {
        let id = format!("user-{}", crypto::random_hex(4));
        let hash = hash_password(password)?;
        self.lock()
            .execute(
                "INSERT INTO users (id, name, password_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![id, name, hash, now()],
            )
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// 用户清单（无哈希）。
    pub fn users(&self) -> Vec<(String, String, i64)> {
        let conn = self.lock();
        let mut stmt =
            match conn.prepare("SELECT id, name, created_at FROM users ORDER BY created_at") {
                Ok(stmt) => stmt,
                Err(_) => return Vec::new(),
            };
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// 改密：吊销该用户全部会话（旧会话立刻失效）。
    pub fn reset_password(&self, name: &str, password: &str) -> Result<(), String> {
        let hash = hash_password(password)?;
        let conn = self.lock();
        let updated = conn
            .execute(
                "UPDATE users SET password_hash = ?2 WHERE name = ?1",
                params![name, hash],
            )
            .map_err(|e| e.to_string())?;
        if updated == 0 {
            return Err("unknown_user".into());
        }
        conn.execute(
            "DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE name = ?1)",
            params![name],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 改名。行 id 不变，所以**已有会话不失效**——改的是登录名，不是身份。
    /// 用改名而不是「删了重建」：删了重建会换一个 user id，
    /// 登录记录（audit 里带 user 的那些）也就对不上人了。
    pub fn rename_user(&self, old: &str, new: &str) -> Result<(), String> {
        let conn = self.lock();
        let updated = conn
            .execute(
                "UPDATE users SET name = ?2 WHERE name = ?1",
                params![old, new],
            )
            .map_err(|e| {
                // users.name 上有 UNIQUE，重名要走人话而不是 SQLITE_CONSTRAINT。
                if e.to_string().contains("UNIQUE") {
                    format!("用户 {new} 已存在")
                } else {
                    e.to_string()
                }
            })?;
        if updated == 0 {
            return Err("unknown_user".into());
        }
        Ok(())
    }

    /// 校验用户名+密码（argon2 verify；用户不存在也做一次哑校验防时序探测）。
    pub fn verify_login(&self, name: &str, password: &str) -> Option<String> {
        let row: Option<(String, String)> = {
            let conn = self.lock();
            conn.query_row(
                "SELECT id, password_hash FROM users WHERE name = ?1",
                params![name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .expect("列清单固定")
        };
        match row {
            Some((id, hash)) if verify_password(password, &hash) => Some(id),
            _ => {
                // 哑校验：用户不存在时消耗等量时间，不泄露账号存在性。
                let _ = verify_password(password, &dummy_hash());
                None
            }
        }
    }

    /// 建会话：返回明文 token（只此一次）；库中只存 SHA-256。
    /// 滑动过期 7 天 / 绝对上限 30 天。
    pub fn create_session(&self, user_id: &str, ip: &str) -> String {
        let token = crypto::random_hex(32);
        let hash = crypto::sha256_hex(token.as_bytes());
        let created = now();
        self.lock()
            .execute(
                "INSERT INTO sessions (token_hash, user_id, created_at, expires_at, last_seen_at, last_ip)
                 VALUES (?1, ?2, ?3, ?4, ?3, ?5)",
                params![hash, user_id, created, created + SESSION_ABSOLUTE_SECS, ip],
            )
            .expect("列清单固定");
        token
    }

    /// 校验会话：有效则滑动续期，返回 user_id；否则 None。
    pub fn validate_session(&self, token: &str) -> Option<String> {
        let hash = crypto::sha256_hex(token.as_bytes());
        let conn = self.lock();
        let row: Option<(String, i64, i64)> = conn
            .query_row(
                "SELECT user_id, expires_at, last_seen_at FROM sessions WHERE token_hash = ?1",
                params![hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .expect("列清单固定");
        let (user_id, expires_at, last_seen_at) = row?;
        let current = now();
        if current >= expires_at {
            let _ = conn.execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash]);
            return None;
        }
        // 滑动续期：距上次活跃超过半小时才写库（省写放大）。
        if current - last_seen_at > 1800 {
            let refreshed = (current + SESSION_SLIDING_SECS).min(expires_at);
            let _ = conn.execute(
                "UPDATE sessions SET last_seen_at = ?2, expires_at = ?3 WHERE token_hash = ?1",
                params![hash, current, refreshed],
            );
        }
        Some(user_id)
    }

    /// 登出（吊销单会话）。
    pub fn delete_session(&self, token: &str) {
        let hash = crypto::sha256_hex(token.as_bytes());
        let _ = self
            .lock()
            .execute("DELETE FROM sessions WHERE token_hash = ?1", params![hash]);
    }

    /// 某用户的全部会话（console 设置页；按最近活跃倒序）。
    pub fn user_sessions(&self, user_id: &str) -> Vec<SessionInfo> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT token_hash, created_at, expires_at, last_seen_at, last_ip FROM sessions \
                 WHERE user_id = ?1 ORDER BY last_seen_at DESC",
            )
            .expect("列清单固定");
        let rows = stmt
            .query_map(params![user_id], |row| {
                Ok(SessionInfo {
                    token_hash: row.get(0)?,
                    created_at: row.get(1)?,
                    expires_at: row.get(2)?,
                    last_seen_at: row.get(3)?,
                    last_ip: row.get(4)?,
                })
            })
            .expect("列清单固定");
        rows.filter_map(Result::ok).collect()
    }

    /// 踢会话：只允许踢自己的（user_id 守卫），返回是否命中。
    pub fn kick_session(&self, user_id: &str, token_hash: &str) -> bool {
        let changed = self
            .lock()
            .execute(
                "DELETE FROM sessions WHERE token_hash = ?1 AND user_id = ?2",
                params![token_hash, user_id],
            )
            .unwrap_or(0);
        changed > 0
    }

    /// 活跃会话数（监控用）。
    pub fn session_count(&self) -> i64 {
        self.lock()
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap_or(0)
    }

    /// 测试钩子：把会话直接改成已过期。
    #[cfg(test)]
    pub(crate) fn expire_session_for_test(&self, token: &str) {
        let hash = crypto::sha256_hex(token.as_bytes());
        let _ = self.lock().execute(
            "UPDATE sessions SET expires_at = 1 WHERE token_hash = ?1",
            params![hash],
        );
    }
}

/// 会话滑动窗口与绝对上限（秒）。
pub const SESSION_SLIDING_SECS: i64 = 7 * 24 * 3600;
pub const SESSION_ABSOLUTE_SECS: i64 = 30 * 24 * 3600;

/// KV 同步命名空间白名单（docs/19 §7.2 四族 + 实测实现两族）：写路径与 console 浏览共用。
/// `dsh.profile.<名>.config` 是模式族，中段非空；其余精确匹配。
/// `dsh-home`/`skills` 是 PC 同步实际认领的两族（src-tauri/src/sync/remote.rs:531-534），
/// 2026-11-17 补入：B3 首版只放 docs/19 四族导致线上 skills/dsh-home 推送被 403 拒收。
pub fn kv_namespace_allowed(namespace: &str) -> bool {
    match namespace {
        "qianxun.settings" | "qianxun.mobileui" | "plugins.pinned" | "dsh-home" | "skills" => true,
        _ => {
            namespace.starts_with("dsh.profile.")
                && namespace.ends_with(".config")
                && namespace.len() > "dsh.profile..config".len()
        }
    }
}

/// 哑哈希（用户不存在时的等时校验靶）。
fn dummy_hash() -> String {
    use std::sync::OnceLock;
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY
        .get_or_init(|| hash_password("timing-equalizer").expect("哑哈希生成"))
        .clone()
}

fn hash_password(password: &str) -> Result<String, String> {
    use argon2::password_hash::{PasswordHasher, SaltString};
    let salt = SaltString::generate(&mut rand::rngs::OsRng);
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::PasswordVerifier;
    let Ok(parsed) = argon2::PasswordHash::new(hash) else {
        return false;
    };
    argon2::Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_in_memory().expect("内存库")
    }

    #[test]
    fn 迁移幂等且版本推进() {
        let db = db();
        let version: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
    }

    #[test]
    fn 用户与会话往返() {
        let db = db();
        db.add_user("admin", "correct-horse").expect("预置用户");
        assert_eq!(db.users().len(), 1);
        // 正确密码 → Some(user_id)；错误/未知用户 → None。
        assert!(db.verify_login("admin", "correct-horse").is_some());
        assert!(db.verify_login("admin", "wrong").is_none());
        assert!(db.verify_login("ghost", "whatever").is_none());
        // 会话：建→验→登出→验失效。
        let user_id = db.verify_login("admin", "correct-horse").unwrap();
        let session = db.create_session(&user_id, "127.0.0.1");
        assert_eq!(db.validate_session(&session), Some(user_id.clone()));
        db.delete_session(&session);
        assert_eq!(db.validate_session(&session), None);
        // 改密 → 全部旧会话吊销。
        let session2 = db.create_session(&user_id, "127.0.0.1");
        db.reset_password("admin", "new-password").expect("改密");
        assert_eq!(db.validate_session(&session2), None);
        assert!(db.verify_login("admin", "new-password").is_some());
    }

    #[test]
    fn 改名换的是登录名不是身份() {
        let db = db();
        let id = db.add_user("manager", "old-password").expect("预置");
        let user_id = db.verify_login("manager", "old-password").expect("登录");
        assert_eq!(id, user_id);
        let session = db.create_session(&user_id, "127.0.0.1");

        db.rename_user("manager", "maxu").expect("改名");

        // 登录名换了，密码没换：旧名字登不进去，新名字进得去。
        assert!(db.verify_login("manager", "old-password").is_none());
        assert!(db.verify_login("maxu", "old-password").is_some());
        // 行 id 没动，所以已登录的会话继续有效——这是「改名」与「删了重建」的关键差别。
        assert_eq!(db.validate_session(&session), Some(user_id));
        assert_eq!(db.users().len(), 1);
        assert_eq!(db.users()[0].0, id, "行 id 不该变");
    }

    #[test]
    fn 改名的两种失败都说人话() {
        let db = db();
        db.add_user("manager", "p").expect("预置");
        db.add_user("maxu", "p").expect("预置");

        // 重名：撞 users.name 的 UNIQUE，但对外不能甩一句 SQLITE_CONSTRAINT。
        let clash = db.rename_user("manager", "maxu").expect_err("重名应失败");
        assert!(clash.contains("已存在"), "实际是：{clash}");
        // 源用户不存在。
        assert_eq!(
            db.rename_user("ghost", "who")
                .expect_err("应为 unknown_user"),
            "unknown_user"
        );
        // 两次失败都没把行弄乱。
        let names: Vec<String> = db.users().into_iter().map(|(_, name, _)| name).collect();
        assert_eq!(names, vec!["manager".to_string(), "maxu".to_string()]);
    }

    #[test]
    fn 会话过期即失效() {
        let db = db();
        db.add_user("u", "p").expect("预置");
        let user_id = db.verify_login("u", "p").unwrap();
        let session = db.create_session(&user_id, "127.0.0.1");
        db.expire_session_for_test(&session);
        assert_eq!(db.validate_session(&session), None);
    }

    #[test]
    fn 实例凭据往返与轮换() {
        let db = db();
        let token = db.add_instance("inst-1", "书房主机").expect("建档");
        assert!(db.instance_auth("inst-1", &token));
        assert!(!db.instance_auth("inst-1", "错的"));
        assert!(!db.instance_auth("inst-2", &token));
        let new_token = db.rotate_instance_token("inst-1", None).expect("轮换");
        assert!(!db.instance_auth("inst-1", &token), "旧 token 立即失效");
        assert!(db.instance_auth("inst-1", &new_token));
    }

    #[test]
    fn 设备鉴权与撤销() {
        let db = db();
        let token = db.import_device("手机", None).expect("导入");
        let device = db.device_auth(&token).expect("有效");
        assert_eq!(device.name, "手机");
        db.revoke_device(&device.id, "test").expect("撤销");
        assert!(db.device_auth(&token).is_none(), "撤销即时生效");
    }

    /// 撤销必须可逆——这是控制台 5 秒撤销 toast 的前提（docs/20 §4.4）。
    /// 曾经的实现是在撤销路径里轮换 token，那会让「撤销」在物理上不成立。
    #[test]
    fn 撤销只翻标志_恢复后原凭据重新生效() {
        let db = db();
        let token = db.import_device("手机", None).expect("导入");
        let device = db.device_auth(&token).expect("有效");
        db.revoke_device(&device.id, "test").expect("撤销");
        assert!(db.device_auth(&token).is_none());
        db.restore_device(&device.id).expect("恢复");
        let back = db.device_auth(&token).expect("原凭据直接可用");
        assert_eq!(back.token_hash, device.token_hash, "凭据没被动过");
    }

    #[test]
    fn 批量吊销与凭据轮换() {
        let db = db();
        let first = db.import_device("甲", None).expect("导入");
        let second = db.import_device("乙", None).expect("导入");
        assert_eq!(db.revoke_all_devices().expect("批量"), 2);
        assert!(db.device_auth(&first).is_none() && db.device_auth(&second).is_none());
        // 幂等：再点一次没有可吊销的
        assert_eq!(db.revoke_all_devices().expect("再吊销"), 0);
        // 轮换后旧凭据失效、新凭据可用；库里仍只存哈希。
        let id = db.device_rows()[0].id.clone();
        db.restore_device(&id).expect("恢复");
        let (plain, issued, expires) = db.rotate_device_token(&id).expect("轮换");
        assert!(expires > issued);
        assert!(db.device_auth(&plain).is_some());
        let stored = db.device_rows()[0].credential_hint.clone();
        assert!(stored.is_some(), "轮换后有掩码提示");
        assert!(!stored.unwrap().contains(&plain[6..]), "提示不含明文");
    }

    #[test]
    fn 计量按小时桶累加() {
        let db = db();
        let bucket = unix_now().div_euclid(3600) * 3600;
        db.flush_metrics(&[
            MetricRow {
                bucket,
                instance_id: "i1".into(),
                device_id: "dev-a".into(),
                class: "page".into(),
                bytes: 1000,
                rejected: 0,
                shed: 0,
            },
            MetricRow {
                bucket,
                instance_id: "i1".into(),
                device_id: "dev-a".into(),
                class: "page".into(),
                bytes: 500,
                rejected: 2,
                shed: 1,
            },
        ])
        .expect("落库");
        // 同一格累加，不是覆盖。
        assert_eq!(db.device_bytes_24h(bucket - 3600).get("dev-a"), Some(&1500));
        assert_eq!(db.instance_bytes_1h("i1", bucket), 1500);
        assert_eq!(db.throttle_24h(bucket - 3600), (3, 0));
        // 交互类的限流单独计数（概览的两条限流口径）。
        db.flush_metrics(&[MetricRow {
            bucket,
            instance_id: "i1".into(),
            device_id: "dev-a".into(),
            class: "interactive".into(),
            bytes: 10,
            rejected: 4,
            shed: 1,
        }])
        .expect("落库");
        assert_eq!(db.throttle_24h(bucket - 3600), (8, 5));
        // 桶形：只回有流量的桶，缺桶由 web 层的 dense_24 补 0（不跳格）。
        db.flush_metrics(&[MetricRow {
            bucket: bucket - 3600,
            instance_id: "i1".into(),
            device_id: "dev-a".into(),
            class: "page".into(),
            bytes: 7,
            rejected: 0,
            shed: 0,
        }])
        .expect("落库");
        let shape = db.device_traffic_24h("dev-a", bucket - 2 * 3600);
        assert_eq!(shape.len(), 2, "两格有流量");
        assert_eq!(shape[0], (bucket - 3600, 7));
    }

    #[test]
    fn 审计按前缀过滤与游标翻页() {
        let db = db();
        for event in ["login.ok", "login.fail", "pair.grant", "device.revoke"] {
            db.audit(event, None, None, "{}");
        }
        let all = db.audit_query(None, None, None, None, None, 10);
        assert_eq!(all.len(), 4, "默认按 id 倒序");
        let logins = db.audit_query(Some("login"), None, None, None, None, 10);
        assert_eq!(logins.len(), 2);
        assert!(logins.iter().all(|row| row.event.starts_with("login")));
        // 游标翻页：拿最后一条的 id 当游标，后面不该再有它自己。
        let first_page = db.audit_query(None, None, None, None, None, 3);
        let cursor = first_page.last().expect("至少 3 条").id;
        let second_page = db.audit_query(None, None, None, None, Some(cursor), 3);
        assert_eq!(second_page.len(), 1);
        assert!(second_page.iter().all(|row| row.id < cursor));
    }

    #[test]
    fn 配对码状态机四态() {
        let db = db();
        let (code, expires) = db.create_pair_code("console").expect("上架");
        assert_eq!(
            db.pair_state(&code),
            PairState::Pending {
                expires_at: expires
            }
        );
        assert_eq!(db.pair_state("ZZZZZZ"), PairState::Unknown);
        db.redeem_pair_code(&code).expect("兑换");
        assert_eq!(db.pair_state(&code), PairState::Used { device_name: None });
    }

    #[test]
    fn 配对码一次性与时效() {
        let db = db();
        let (code, expires) = db.create_pair_code("inst-1").expect("上架");
        assert!(expires > now());
        assert_eq!(db.redeem_pair_code(&code), Ok("ok"));
        assert_eq!(db.redeem_pair_code(&code), Err("used"), "一次性");
        let (other, _) = db.create_pair_code("inst-1").unwrap();
        assert_ne!(code, other);
        assert_eq!(db.redeem_pair_code("FFFFFFFF"), Err("unknown"));
    }

    /// 一个动作只留一条审计。
    ///
    /// 曾经控制台发码/吊销各写两条（`pair.create` + `pair.console_create`），
    /// 审计列表里一次点击读起来像出了两次事。来源改记在 detail 里，事件名只留
    /// 一个——这条测试就是为了不让双写再回来。
    #[test]
    fn 一次动作只写一条审计() {
        let db = db();
        db.create_pair_code("console").expect("上架");
        let code_events = db.audit_query(Some("pair"), None, None, None, None, 50);
        assert_eq!(code_events.len(), 1, "发码只有一条：{code_events:?}");
        assert_eq!(code_events[0].event, "pair.create");

        let token = db.import_device("手机", None).expect("导入");
        let device = db.device_auth(&token).expect("有效");
        db.revoke_device(&device.id, "console").expect("吊销");
        let revoke_events = db.audit_query(Some("device.revoke"), None, None, None, None, 50);
        assert_eq!(revoke_events.len(), 1, "吊销只有一条：{revoke_events:?}");
    }

    #[test]
    fn 审计带上来源() {
        let db = db();
        db.create_pair_code("console").expect("上架");
        let token = db.import_device("手机", None).expect("导入");
        let device = db.device_auth(&token).expect("有效");
        db.revoke_device(&device.id, "console").expect("吊销");
        let rows = db.audit_query(None, None, None, None, None, 10);
        let created = rows.iter().find(|row| row.event == "pair.create").unwrap();
        assert!(
            created.detail_json.contains("\"via\":\"console\""),
            "{}",
            created.detail_json
        );
        let revoked = rows
            .iter()
            .find(|row| row.event == "device.revoke")
            .unwrap();
        assert!(revoked.detail_json.contains("\"via\":\"console\""));
    }

    #[test]
    fn 手工导入保留指定token() {
        let db = db();
        let token = db
            .import_device("旧手机", Some("legacy-token"))
            .expect("导入");
        assert_eq!(token, "legacy-token");
        assert!(db.device_auth("legacy-token").is_some());
    }

    #[test]
    fn 同步四表随迁移建齐() {
        let db = db();
        let names: Vec<String> = db
            .conn
            .lock()
            .unwrap()
            .prepare("SELECT name FROM sqlite_master WHERE type='table'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for table in ["notes", "kv", "change_log", "blobs", "note_versions"] {
            assert!(names.iter().any(|n| n == table), "缺表 {table}");
        }
    }

    #[test]
    fn 笔记cas创建更新冲突与墓碑() {
        let db = db();
        let put = |base, body: &[u8], deleted| {
            db.note_put(
                "n-1", base, "标题", "[]", "", false, body, deleted, None, "dev-1",
            )
        };
        // 新建：baseRev=0 → rev 1。
        match put(0, b"v1", false).expect("创建") {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 1),
            SyncWrite::Conflict { rev, .. } => panic!("新键不该冲突：{rev}"),
        }
        // 旧 baseRev 再写 → 冲突，返回服务端当前态（前端可据此做三路合并）。
        match put(0, b"v2", false).expect("写库") {
            SyncWrite::Conflict {
                rev, content_hash, ..
            } => {
                assert_eq!(rev, 1);
                assert_eq!(
                    content_hash,
                    crypto::sha256_hex(b"v1"),
                    "冲突带当前正文指纹"
                );
            }
            SyncWrite::Applied { .. } => panic!("旧 baseRev 竟然写进去了"),
        }
        // 匹配 baseRev → rev 2；再拿旧值 → 冲突。
        match put(1, b"v2", false).expect("更新") {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 2),
            SyncWrite::Conflict { .. } => panic!("baseRev=1 应命中"),
        }
        assert!(matches!(
            put(1, b"v3", false).unwrap(),
            SyncWrite::Conflict { rev: 2, .. }
        ));
        // 墓碑：rev 递增、标题保留（列表还要展示）；增量行不下发正文。
        match put(2, b"", true).expect("删除") {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 3),
            SyncWrite::Conflict { .. } => panic!("baseRev=2 应命中"),
        }
        let changes = db.sync_changes(0, 100).expect("增量");
        let tomb = changes.last().expect("至少一条");
        assert!(tomb.deleted && tomb.content.is_none() && tomb.title == "标题");
        assert_eq!(tomb.size, 0, "墓碑对外报 size=0（协议不变）");
        // 行内正文保留（B1 回收站）：restore 能带回 body。
        let row = db.note_get("n-1").expect("读库").expect("行存在");
        assert!(row.deleted);
        assert_eq!(row.content.as_deref(), Some(&b"v2"[..]), "墓碑保留正文");
        match db
            .note_put(
                "n-1",
                3,
                "标题",
                "[]",
                "",
                false,
                &row.content.unwrap(),
                false,
                None,
                "dev-1",
            )
            .expect("恢复")
        {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 4),
            SyncWrite::Conflict { .. } => panic!("baseRev=3 应命中"),
        }
        let restored = db.note_get("n-1").expect("读库").expect("行存在");
        assert!(!restored.deleted);
        assert_eq!(restored.content.as_deref(), Some(&b"v2"[..]));
    }

    #[test]
    fn tags归一为数组兼容旧存储() {
        // 权威形态：JSON 数组文本 → 字符串数组。
        assert_eq!(tags_array(r#"["甲","乙"]"#), vec!["甲", "乙"]);
        assert_eq!(tags_array("[]"), Vec::<String>::new());
        // 非字符串元素过滤（与 PC remote_tags 一致）。
        assert_eq!(tags_array(r#"["a",1,null,"b"]"#), vec!["a", "b"]);
        // 双重编码旧形态：JSON 字符串里再包一层数组。
        assert_eq!(tags_array(r#""[\"a\",\"b\"]""#), vec!["a", "b"]);
        // 解析失败回空，不 panic。
        assert_eq!(tags_array("not-json"), Vec::<String>::new());
        assert_eq!(tags_array(""), Vec::<String>::new());
        assert_eq!(tags_array(r#"{"a":1}"#), Vec::<String>::new());
    }

    #[test]
    fn 笔记列表搜索标签与回收站过滤() {
        let db = db();
        db.note_put(
            "n-a",
            0,
            "采购清单",
            r#"["生活","清单"]"#,
            "",
            false,
            "牛奶 面包".as_bytes(),
            false,
            Some(3000),
            "dev",
        )
        .unwrap();
        db.note_put(
            "n-b",
            0,
            "工作备忘",
            r#"["工作"]"#,
            "",
            false,
            "写周报".as_bytes(),
            false,
            Some(2000),
            "dev",
        )
        .unwrap();
        db.note_put(
            "n-c",
            0,
            "生活随笔",
            r#"["生活"]"#,
            "",
            false,
            "牛奶产地考察".as_bytes(),
            false,
            Some(1000),
            "dev",
        )
        .unwrap();
        // q 搜正文（LIKE），也搜标题。
        let hits = db.note_list("牛奶", "", "", false, 100).expect("搜索");
        assert_eq!(hits.len(), 2, "正文命中两篇");
        let hits = db.note_list("周报", "", "", false, 100).expect("搜索");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "n-b");
        let hits = db.note_list("采购", "", "", false, 100).expect("搜标题");
        assert_eq!(hits[0].id, "n-a");
        // LIKE 通配符是字面量不是模式。
        assert!(db
            .note_list("%", "", "", false, 100)
            .expect("转义")
            .is_empty());
        // tag 精确匹配：「生活」不命中只有「生活随笔」标题的干扰项，子串不互相命中。
        let hits = db.note_list("", "生活", "", false, 100).expect("标签");
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|row| row.content.is_none()), "列表不带正文");
        assert!(db
            .note_list("", "活", "", false, 100)
            .expect("子串")
            .is_empty());
        // mtime 降序。
        let all = db.note_list("", "", "", false, 100).expect("全量");
        assert_eq!(all[0].id, "n-a");
        // 删除 → 默认列表不见；includeDeleted 可见且带 deleted 标记。
        db.note_put(
            "n-b",
            1,
            "工作备忘",
            r#"["工作"]"#,
            "",
            false,
            b"",
            true,
            None,
            "dev",
        )
        .unwrap();
        assert_eq!(db.note_list("", "", "", false, 100).expect("默认").len(), 2);
        let all = db.note_list("", "", "", true, 100).expect("含墓碑");
        assert_eq!(all.len(), 3);
        assert!(all.iter().find(|row| row.id == "n-b").unwrap().deleted);
        // q 也能搜到墓碑保留的正文（includeDeleted 时）。
        let hits = db.note_list("周报", "", "", true, 100).expect("搜墓碑");
        assert_eq!(hits.len(), 1);
        // limit 生效。
        assert_eq!(db.note_list("", "", "", false, 1).expect("限页").len(), 1);
        // note_get：单篇带正文；未知 id 为 None。
        let row = db.note_get("n-a").expect("读库").expect("存在");
        assert_eq!(row.content.as_deref(), Some(&"牛奶 面包".as_bytes()[..]));
        assert_eq!(row.title, "采购清单");
        assert!(db.note_get("no-such").expect("读库").is_none());
    }

    #[test]
    fn 增量游标单调可续读() {
        let db = db();
        db.note_put("a", 0, "甲", "[]", "", false, b"1", false, None, "dev")
            .unwrap();
        db.kv_put(
            "qianxun.settings",
            "theme",
            0,
            Some(br#""dark""#),
            false,
            "dev",
        )
        .unwrap();
        db.note_put("b", 0, "乙", "[]", "", false, b"2", false, None, "dev")
            .unwrap();
        let all = db.sync_changes(0, 500).expect("全量");
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].key, "a");
        assert_eq!(all[1].kind, "kv");
        assert_eq!(all[2].key, "b");
        assert!(
            all.windows(2).all(|w| w[0].cursor < w[1].cursor),
            "cursor 单调"
        );
        // 从第二条的 cursor 续读 → 只剩第三条；读完 → 空。
        let rest = db.sync_changes(all[1].cursor, 500).expect("续读");
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].key, "b");
        assert!(db
            .sync_changes(all[2].cursor, 500)
            .expect("读完")
            .is_empty());
        // limit 生效：cursor=0 只给 1 条。
        assert_eq!(db.sync_changes(0, 1).expect("限页").len(), 1);
    }

    #[test]
    fn kv_cas与墓碑() {
        let db = db();
        let put = |base, value: Option<&[u8]>, deleted| {
            db.kv_put("qianxun.settings", "theme", base, value, deleted, "dev")
        };
        match put(0, Some(br#""dark""#), false).expect("创建") {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 1),
            SyncWrite::Conflict { .. } => panic!("新键不该冲突"),
        }
        match put(0, Some(br#""light""#), false).expect("再写") {
            SyncWrite::Conflict {
                rev, content_hash, ..
            } => {
                assert_eq!(rev, 1);
                assert_eq!(content_hash, crypto::sha256_hex(br#""dark""#));
            }
            SyncWrite::Applied { .. } => panic!("旧 baseRev 竟然写进去了"),
        }
        match put(1, Some(br#""light""#), false).expect("更新") {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 2),
            SyncWrite::Conflict { .. } => panic!("baseRev=1 应命中"),
        }
        // 墓碑：rev 递增，增量行带 deleted 标记且值清空。
        match put(2, None, true).expect("删除") {
            SyncWrite::Applied { rev, .. } => assert_eq!(rev, 3),
            SyncWrite::Conflict { .. } => panic!("baseRev=2 应命中"),
        }
        let changes = db.sync_changes(0, 500).expect("增量");
        let tomb = changes.last().expect("至少一条");
        assert!(tomb.deleted && tomb.content.is_none());
        assert_eq!(tomb.namespace, "qianxun.settings");
    }

    #[test]
    fn blob内外置分界与哈希校验() {
        let db = db();
        // 小正文内联；大正文只给指纹，内容走 blob。
        db.note_put(
            "small", 0, "小", "[]", "", false, b"tiny", false, None, "dev",
        )
        .unwrap();
        let big = vec![b'a'; SYNC_INLINE_MAX + 1];
        db.note_put("big", 0, "大", "[]", "", false, &big, false, None, "dev")
            .unwrap();
        let changes = db.sync_changes(0, 500).expect("增量");
        let small = changes.iter().find(|c| c.key == "small").unwrap();
        assert_eq!(small.content.as_deref(), Some(&b"tiny"[..]));
        let large = changes.iter().find(|c| c.key == "big").unwrap();
        assert_eq!(large.content, None, "超限不内联");
        assert_eq!(large.content_hash, crypto::sha256_hex(&big));
        assert_eq!(
            db.blob_get(&large.content_hash)
                .expect("读 blob")
                .as_deref(),
            Some(&big[..]),
            "超限正文已镜像进 blobs"
        );
        // blob_put：哈希不符拒绝；相符幂等。
        assert!(db.blob_put("deadbeef", b"x").is_err());
        let hash = crypto::sha256_hex(b"x");
        db.blob_put(&hash, b"x").expect("写入");
        db.blob_put(&hash, b"x").expect("重复写幂等");
        assert_eq!(db.blob_get(&hash).unwrap().as_deref(), Some(&b"x"[..]));
        assert_eq!(db.blob_get(&"0".repeat(64)).unwrap(), None, "未知指纹为空");
    }

    #[test]
    fn v7迁移补列默认值与快照表() {
        let db = db();
        let conn = db.conn.lock().unwrap();
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(notes)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(cols.iter().any(|c| c == "folder"), "notes 缺 folder 列");
        assert!(cols.iter().any(|c| c == "pinned"), "notes 缺 pinned 列");
        // 模拟 v6 旧行（不带新列写入）→ 默认 ''/0，向后兼容。
        conn.execute(
            "INSERT INTO notes (id, rev, deleted, title, tags, mtime_ms, size,
             content_hash, updated_by, updated_at)
             VALUES ('legacy', 1, 0, '旧笔记', '[]', 0, 0, '', 'dev', 0)",
            [],
        )
        .unwrap();
        drop(conn);
        let row = db.note_get("legacy").expect("读库").expect("存在");
        assert_eq!(row.folder, "");
        assert!(!row.pinned);
        assert!(db.note_versions("legacy").expect("快照列表").is_empty());
    }

    #[test]
    fn 快照随写生成且保留最近50版() {
        let db = db();
        // 首版带 folder/tags/title，次版改名换文件夹 → 快照记旧态。
        db.note_put(
            "n1",
            0,
            "旧题",
            r#"["t1"]"#,
            "旧地",
            false,
            b"v1",
            false,
            None,
            "dev",
        )
        .unwrap();
        db.note_put(
            "n1",
            1,
            "新题",
            r#"["t2"]"#,
            "新地",
            true,
            b"v2",
            false,
            None,
            "dev",
        )
        .unwrap();
        let ver1 = db
            .note_version_get("n1", 1)
            .expect("读库")
            .expect("快照存在");
        assert_eq!(ver1.title, "旧题");
        assert_eq!(ver1.folder, "旧地");
        assert_eq!(tags_array(&ver1.tags), vec!["t1"]);
        assert_eq!(ver1.content.as_deref(), Some(&b"v1"[..]));
        assert_eq!(ver1.body_blob_sha, crypto::sha256_hex(b"v1"));
        assert!(ver1.created_at > 0);
        assert_eq!(
            db.blob_get(&ver1.body_blob_sha).expect("blob").as_deref(),
            Some(&b"v1"[..]),
            "快照正文统一落 blobs"
        );
        let cur = db.note_get("n1").expect("读库").expect("存在");
        assert_eq!(cur.folder, "新地");
        assert!(cur.pinned);
        // 写到 rev 55 → 快照 rev 1..54 裁剪到最近 50 版（rev 5..54）。
        for rev in 3..=55i64 {
            let body = format!("v{rev}");
            db.note_put(
                "n1",
                rev - 1,
                "新题",
                "[]",
                "新地",
                true,
                body.as_bytes(),
                false,
                None,
                "dev",
            )
            .unwrap();
        }
        let versions = db.note_versions("n1").expect("快照列表");
        assert_eq!(versions.len(), NOTE_VERSIONS_MAX as usize);
        assert_eq!(versions[0].rev, 54, "rev 降序");
        assert_eq!(versions.last().unwrap().rev, 5, "最旧快照被裁掉");
        assert!(versions.iter().all(|v| v.content.is_none()), "列表不带正文");
        assert!(db.note_version_get("n1", 4).expect("读库").is_none());
        let ver54 = db.note_version_get("n1", 54).expect("读库").expect("存在");
        assert_eq!(ver54.content.as_deref(), Some(&b"v54"[..]));
        // 空正文快照：body_blob_sha=''，物化为 Some(空)。
        db.note_put("n2", 0, "空", "[]", "", false, b"", false, None, "dev")
            .unwrap();
        db.note_put("n2", 1, "空2", "[]", "", false, b"x", false, None, "dev")
            .unwrap();
        let empty = db.note_version_get("n2", 1).expect("读库").expect("存在");
        assert_eq!(empty.body_blob_sha, "");
        assert_eq!(empty.content.as_deref(), Some(&b""[..]));
        assert!(db.note_version_get("n2", 99).expect("读库").is_none());
    }

    #[test]
    fn 硬删清理孤儿blob并保留共享引用() {
        let db = db();
        let h_shared = crypto::sha256_hex(b"shared");
        let h_a2 = crypto::sha256_hex(b"a2");
        db.note_put("A", 0, "甲", "[]", "", false, b"shared", false, None, "dev")
            .unwrap();
        db.note_put("A", 1, "甲", "[]", "", false, b"a2", false, None, "dev")
            .unwrap();
        db.note_put("B", 0, "乙", "[]", "", false, b"shared", false, None, "dev")
            .unwrap();
        db.kv_put("ns", "k", 0, Some(b"shared"), false, "dev")
            .unwrap();
        // 硬删 A：行+快照真删；a2 成孤儿被清；shared 仍被 B/kv 引用保留。
        assert!(db.note_hard_delete("A", "dev").expect("硬删"));
        assert!(db.note_get("A").expect("读库").is_none());
        assert!(db.note_versions("A").expect("快照").is_empty());
        assert!(
            db.blob_get(&h_a2).expect("blob").is_none(),
            "孤儿 blob 被清"
        );
        assert!(
            db.blob_get(&h_shared).expect("blob").is_some(),
            "共享引用保留"
        );
        // 硬删 B：kv 值仍引用 shared → 保留。
        assert!(db.note_hard_delete("B", "dev").expect("硬删"));
        assert!(db.blob_get(&h_shared).expect("blob").is_some());
        // kv 墓碑清值后，最后一篇引用者硬删 → shared 成孤儿被清。
        db.kv_put("ns", "k", 1, None, true, "dev").unwrap();
        db.note_put("C", 0, "丙", "[]", "", false, b"shared", false, None, "dev")
            .unwrap();
        assert!(db.note_hard_delete("C", "dev").expect("硬删"));
        assert!(db.blob_get(&h_shared).expect("blob").is_none());
        // 软删墓碑行 content_hash='' 但正文保留：硬删仍按实算哈希清孤儿。
        let h_d = crypto::sha256_hex(b"d-body");
        db.note_put("D", 0, "丁", "[]", "", false, b"d-body", false, None, "dev")
            .unwrap();
        db.note_put("D", 1, "丁", "[]", "", false, b"", true, None, "dev")
            .unwrap();
        assert!(db.note_hard_delete("D", "dev").expect("硬删"));
        assert!(db.blob_get(&h_d).expect("blob").is_none());
        // 未知 id → false（HTTP 404，客户端幂等）。
        assert!(!db.note_hard_delete("ghost", "dev").expect("硬删"));
        // change_log 墓碑：rev=cur+1，sync_changes 合成 purged 最小墓碑。
        let changes = db.sync_changes(0, 500).expect("增量");
        let tomb = changes.iter().rev().find(|c| c.key == "A").expect("墓碑");
        assert!(tomb.deleted && tomb.purged);
        assert_eq!(tomb.rev, 3);
        assert_eq!(tomb.title, "");
        assert!(tomb.content.is_none());
    }

    #[test]
    fn folder前缀过滤与pinned排序() {
        let db = db();
        let put = |id, folder: &str, pinned, mtime: i64| {
            db.note_put(
                id,
                0,
                id,
                "[]",
                folder,
                pinned,
                b"x",
                false,
                Some(mtime),
                "dev",
            )
            .unwrap();
        };
        put("n1", "工作", false, 1000);
        put("n2", "工作/项目A", false, 3000);
        put("n3", "工作/项目A/子", false, 2000);
        put("n4", "生活", false, 4000);
        put("n5", "", true, 500);
        put("n6", "工作", true, 100);
        // 前缀过滤含子文件夹；置顶优先，其余 mtime 降序。
        let hits = db.note_list("", "", "工作", false, 100).expect("过滤");
        let ids: Vec<&str> = hits.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["n6", "n2", "n3", "n1"]);
        // 尾斜杠归一。
        let rows2 = db.note_list("", "", "工作/", false, 100).expect("过滤");
        let ids2: Vec<&str> = rows2.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids2, ids);
        let rows_sub = db
            .note_list("", "", "工作/项目A", false, 100)
            .expect("子层");
        let sub: Vec<&str> = rows_sub.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(sub, vec!["n2", "n3"]);
        // 空 folder = 不过滤；全局置顶优先。
        let rows_all = db.note_list("", "", "", false, 100).expect("全量");
        let all: Vec<&str> = rows_all.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(all, vec!["n5", "n6", "n4", "n2", "n3", "n1"]);
        // LIKE 通配符在 folder 里也是字面量。
        put("n7", "工%作", false, 10);
        put("n8", "工X作", false, 20);
        let rows_esc = db.note_list("", "", "工%作", false, 100).expect("转义");
        let esc: Vec<&str> = rows_esc.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(esc, vec!["n7"]);
        // folders 全集（DISTINCT 非空，字典序）；软删后默认不含其文件夹。
        let mut expected = vec![
            "工作",
            "工作/项目A",
            "工作/项目A/子",
            "生活",
            "工%作",
            "工X作",
        ];
        expected.sort();
        assert_eq!(db.note_folders(false).expect("文件夹"), expected);
        db.note_put("n4", 1, "n4", "[]", "生活", false, b"", true, None, "dev")
            .unwrap();
        assert!(!db
            .note_folders(false)
            .expect("文件夹")
            .contains(&"生活".to_string()));
        assert!(db
            .note_folders(true)
            .expect("含墓碑")
            .contains(&"生活".to_string()));
    }

    #[test]
    fn 硬删墓碑purged下发且软删不带() {
        let db = db();
        db.note_put(
            "p", 0, "标题", "[]", "工作", true, b"v1", false, None, "dev",
        )
        .unwrap();
        db.note_put("p", 1, "标题", "[]", "工作", true, b"", true, None, "dev")
            .unwrap();
        // 软删墓碑：行仍在 → purged=false，title/folder/pinned 保留。
        let changes = db.sync_changes(0, 500).expect("增量");
        let soft = changes.last().expect("至少一条");
        assert!(soft.deleted && !soft.purged);
        assert_eq!(soft.title, "标题");
        assert_eq!(soft.folder, "工作");
        assert!(soft.pinned);
        let cursor = soft.cursor;
        // 硬删 → 新墓碑 purged=true，最小字段，无正文。
        assert!(db.note_hard_delete("p", "dev").expect("硬删"));
        let rest = db.sync_changes(cursor, 500).expect("续读");
        assert_eq!(rest.len(), 1);
        let hard = &rest[0];
        assert!(hard.deleted && hard.purged);
        assert_eq!(hard.rev, 3);
        assert_eq!(hard.title, "");
        assert_eq!(hard.tags, "[]");
        assert_eq!(hard.folder, "");
        assert!(!hard.pinned);
        assert_eq!(hard.size, 0);
        assert!(hard.content.is_none());
        // 全量重拉：历史非墓碑条目跳过（不复活），墓碑条目都合成为 purged。
        let full = db.sync_changes(0, 500).expect("全量");
        let p_rows: Vec<&SyncChange> = full.iter().filter(|c| c.key == "p").collect();
        assert_eq!(p_rows.len(), 2);
        assert!(p_rows.iter().all(|c| c.deleted && c.purged));
    }

    #[test]
    fn token_subject设备优先于实例() {
        let db = db();
        let device_token = db.import_device("手机", Some("dev-tok")).expect("导入");
        let device = db.device_auth(&device_token).unwrap();
        let instance_token = db.add_instance("inst-1", "书房主机").expect("建档");
        assert_eq!(
            db.token_subject("dev-tok").as_deref(),
            Some(device.id.as_str()),
            "设备凭据命中设备 id"
        );
        assert_eq!(
            db.token_subject(&instance_token).as_deref(),
            Some("inst-1"),
            "实例 token 命中实例 id（PC 直连用）"
        );
        assert_eq!(db.token_subject("no-such").as_deref(), None);
        db.revoke_device(&device.id, "test").expect("撤销");
        assert_eq!(db.token_subject("dev-tok").as_deref(), None, "撤销即时生效");
    }

    #[test]
    fn 实例token_ttl过期即拒_轮换可设可清() {
        let db = db();
        let token = db.add_instance("inst-1", "书房主机").expect("建档");
        // 存量语义：建档不带 TTL → NULL → 不过期（向后兼容）。
        assert_eq!(db.instances()[0].expires_at, None);
        assert!(db.instance_auth("inst-1", &token));
        // 轮换带 TTL：未到期可用，expires_at 落库。
        let timed = db
            .rotate_instance_token("inst-1", Some(3600))
            .expect("带 TTL 轮换");
        assert!(db.instances()[0].expires_at.is_some());
        assert!(db.instance_auth("inst-1", &timed));
        assert_eq!(db.token_subject(&timed).as_deref(), Some("inst-1"));
        // 过期（负 TTL 直接落在过去）：鉴权与 subject 双路都拒。
        let expired = db
            .rotate_instance_token("inst-1", Some(-10))
            .expect("过期轮换");
        assert!(!db.instance_auth("inst-1", &expired), "过期 token 必须拒");
        assert_eq!(db.token_subject(&expired), None, "subject 路径同样拒");
        // 再轮换不带 TTL → 清除过期，恢复不过期。
        let plain = db.rotate_instance_token("inst-1", None).expect("清 TTL");
        assert_eq!(db.instances()[0].expires_at, None);
        assert!(db.instance_auth("inst-1", &plain));
    }

    #[test]
    fn 设备改名只动名字() {
        let db = db();
        let token = db.import_device("旧名", None).expect("导入");
        let id = db.device_auth(&token).unwrap().id;
        db.rename_device(&id, "新名").expect("改名");
        let row = db.device_rows().into_iter().find(|d| d.id == id).unwrap();
        assert_eq!(row.name, "新名");
        assert!(db.device_auth(&token).is_some(), "凭据不受改名影响");
        assert!(db.rename_device("ghost", "x").is_err());
    }

    #[test]
    fn 会话列表与踢会话只限本人() {
        let db = db();
        db.add_user("u", "p").expect("预置");
        db.add_user("v", "p").expect("预置");
        let u = db.verify_login("u", "p").unwrap();
        let v = db.verify_login("v", "p").unwrap();
        let s1 = db.create_session(&u, "192.0.2.1");
        let s2 = db.create_session(&u, "192.0.2.2");
        let other = db.create_session(&v, "192.0.2.3");
        let list = db.user_sessions(&u);
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|s| s.last_ip.is_some()));
        // 踢别人的会话：守卫拒绝。
        let other_hash = crypto::sha256_hex(other.as_bytes());
        assert!(!db.kick_session(&u, &other_hash));
        assert!(db.validate_session(&other).is_some());
        // 踢自己的：命中即失效。
        let s1_hash = crypto::sha256_hex(s1.as_bytes());
        assert!(db.kick_session(&u, &s1_hash));
        assert_eq!(db.validate_session(&s1), None);
        assert!(db.validate_session(&s2).is_some());
        assert_eq!(db.user_sessions(&u).len(), 1);
    }

    #[test]
    fn kv白名单与只读浏览() {
        // 白名单判定：三个精确 + profile 模式族；空中段/旁支一律拒。
        assert!(kv_namespace_allowed("qianxun.settings"));
        assert!(kv_namespace_allowed("qianxun.mobileui"));
        assert!(kv_namespace_allowed("plugins.pinned"));
        assert!(kv_namespace_allowed("dsh-home"));
        assert!(kv_namespace_allowed("skills"));
        assert!(kv_namespace_allowed("dsh.profile.default.config"));
        assert!(!kv_namespace_allowed("dsh.profile..config"));
        assert!(!kv_namespace_allowed("dsh.profile.x.config.extra"));
        assert!(!kv_namespace_allowed("evil.namespace"));
        assert!(!kv_namespace_allowed(""));

        let db = db();
        db.kv_put(
            "qianxun.settings",
            "theme",
            0,
            Some(b"\"dark\""),
            false,
            "dev-a",
        )
        .expect("白名单内写入");
        db.kv_put("evil.namespace", "x", 0, Some(b"1"), false, "dev-a")
            .expect("db 层不拦写（拦在 web 写路径），但浏览必须滤掉");
        let list = db.kv_list();
        assert_eq!(list.len(), 1, "白名单外不进浏览列表");
        assert_eq!(list[0].namespace, "qianxun.settings");
        assert_eq!(list[0].size, 6);
        let got = db.kv_get("qianxun.settings", "theme").expect("可读");
        assert_eq!(got.value.as_deref(), Some(&b"\"dark\""[..]));
        assert_eq!(got.rev, 1);
        assert!(
            db.kv_get("evil.namespace", "x").is_none(),
            "白名单外 fail-closed"
        );
        // 墓碑不进列表，但单键可见 deleted 标记。
        db.kv_put("qianxun.settings", "theme", 1, None, true, "dev-a")
            .expect("墓碑");
        assert!(db.kv_list().is_empty());
        assert!(db.kv_get("qianxun.settings", "theme").unwrap().deleted);
    }

    #[test]
    fn 审计按实例与时间窗过滤() {
        let db = db();
        // 直插带确定时刻的行（audit() 只写 now()，测时间窗需要固定 at）。
        db.lock()
            .execute(
                "INSERT INTO audit (at, instance_id, device_id, event, detail_json) VALUES \
                 (1000, 'i1', NULL, 'instance.online', '{}'), \
                 (2000, 'i1', NULL, 'instance.offline', '{}'), \
                 (2000, 'i2', NULL, 'instance.online', '{}'), \
                 (3000, NULL, 'dev-a', 'device.enter', '{}')",
                [],
            )
            .expect("直插");
        let by_instance = db.audit_query(None, Some("i1"), None, None, None, 10);
        assert_eq!(by_instance.len(), 2);
        let window = db.audit_query(None, None, Some(1500), Some(2500), None, 10);
        assert_eq!(window.len(), 2, "闭开区间 [1500,2500)");
        let combined = db.audit_query(Some("instance"), Some("i2"), Some(0), Some(9999), None, 10);
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].instance_id.as_deref(), Some("i2"));
        // 重连计数：24h 告警的数据源。
        assert_eq!(db.audit_event_count("instance.online", Some("i1"), 0), 1);
        assert_eq!(db.audit_event_count("instance.online", None, 0), 2);
        assert_eq!(db.audit_event_count("instance.online", None, 2500), 0);
    }
}
