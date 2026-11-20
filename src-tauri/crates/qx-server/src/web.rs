//! 边缘 HTTP/WS（docs/19 §3）：路径布局、边缘鉴权（服务器级设备）、cookie 路由、
//! 会话反代（含 101 透传）、治理挂载、配对/舰队静态页与指标。
//!
//! 手机常驻连接纪律（§3.4）：1×WS（remote.mux 会话）+ 1×HTTP(H2)——本模块就是那条 HTTP
//! 与会话代理的落点；控制面 `/api/*` 是统一端点的 HTTP 投影（§4.5）。

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, delete, get, post, put};
use axum::{Json, Router};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;

use crate::db::DeviceRow;
use crate::governance::{Class, Guard, Reject};
use crate::hub::{self, Hub};
use crate::transport;
use crate::tunnel;

/// 请求体上限（与反代层 client_max_body_size 对齐，docs/19 §5.3）。
const MAX_BODY: usize = 16 * 1024 * 1024;

/// 转发前剥离的逐跳/伪造头（docs/19 §4.3）。
const STRIP_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "x-qx-device",
    "x-qx-edge",
];

pub struct EdgeState {
    pub hub: Arc<Hub>,
    /// Host 重写目标（docs/19 §4.3）：结构性无视入站 Host，一律写这个。
    pub public_host: String,
    /// 对外宣称的协议（反代层 https / 直连 http）。
    pub public_proto: &'static str,
    /// 登录/配对爆破限流（IP 键与用户名键共用；内存态，重启清零）。
    pub limiter: Arc<AttemptLimiter>,
    /// 受信代理网段（CIDR）：回环恒受信，此列表为将来 --bind 0.0.0.0 预留，默认空。
    /// 只有受信对端送来的 X-Forwarded-For 才被采信（B3 任务2）。
    pub trusted_proxies: Vec<(IpAddr, u8)>,
}

/// 失败尝试限流：窗口内连续 N 次失败 → 锁定一段时间（登录与配对兑换共用）。
#[derive(Default)]
pub struct AttemptLimiter {
    inner: Mutex<std::collections::HashMap<String, AttemptState>>,
}

#[derive(Default, Clone, Copy)]
struct AttemptState {
    fails: u32,
    first_fail: Option<std::time::Instant>,
    locked_until: Option<std::time::Instant>,
}

const ATTEMPT_WINDOW: Duration = Duration::from_secs(15 * 60);
/// 紧桶：单 IP / 单配对码 / 单设备 token（5 次失败即锁）。
const ATTEMPT_MAX_FAILS: u32 = 5;
/// 宽桶：单用户名（NAT 共享出口 + 手误容忍，20 次才锁）。
const ATTEMPT_USER_MAX_FAILS: u32 = 20;
/// 全局桶：配对兑换总闸（分布式撞码的最后一道，30 次才锁）。
const ATTEMPT_GLOBAL_MAX_FAILS: u32 = 30;
const ATTEMPT_LOCK: Duration = Duration::from_secs(15 * 60);

impl AttemptLimiter {
    /// 锁定中返回剩余秒数。
    fn check(&self, key: &str) -> Result<(), u64> {
        let map = self.inner.lock().expect("限流锁");
        if let Some(state) = map.get(key) {
            if let Some(until) = state.locked_until {
                let now = std::time::Instant::now();
                if now < until {
                    return Err((until - now).as_secs().max(1));
                }
            }
        }
        Ok(())
    }

    fn fail(&self, key: &str) {
        self.fail_n(key, ATTEMPT_MAX_FAILS);
    }

    /// 按桶阈值记一次失败（紧桶 5 / 用户名宽桶 20 / 全局闸 30）。
    fn fail_n(&self, key: &str, max_fails: u32) {
        let mut map = self.inner.lock().expect("限流锁");
        let now = std::time::Instant::now();
        let state = map.entry(key.to_owned()).or_default();
        // 窗口过期则重新计数。
        if let Some(first) = state.first_fail {
            if now.duration_since(first) > ATTEMPT_WINDOW {
                state.fails = 0;
                state.first_fail = None;
                state.locked_until = None;
            }
        }
        state.fails += 1;
        state.first_fail.get_or_insert(now);
        if state.fails >= max_fails {
            state.locked_until = Some(now + ATTEMPT_LOCK);
            state.fails = 0;
            state.first_fail = None;
        }
    }

    fn pass(&self, key: &str) {
        self.inner.lock().expect("限流锁").remove(key);
    }
}

pub fn router(state: Arc<EdgeState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics))
        .route("/qx-ws", any(qx_ws))
        .route("/qx-pair", get(pair_page))
        .route("/api/pair/submit", post(pair_submit))
        // 手机凭据换 HttpOnly Cookie（会话入口；token 不落 URL/日志）。
        .route("/api/enter", post(device_enter))
        .route("/qx-fleet", get(fleet_page))
        .route("/api/fleet", get(fleet_api))
        // ---- 同步（R4 共享数据面：手机/PC 直连 HTTP；设备凭据或 Bearer 实例凭据，
        // docs/19 §7 最小落地，协议定稿见 .local/plan/notes-analysis.md §3/§6）----
        .route("/api/sync/changes", get(sync_changes_api))
        .route("/api/notes", get(sync_notes_list))
        .route(
            "/api/notes/{id}",
            get(sync_note_get)
                .put(sync_note_put)
                .delete(sync_note_delete)
                .layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        // B4 版本历史（设备面）：列表/单版全文/恢复（恢复走同一套 CAS）。
        .route("/api/notes/{id}/versions", get(sync_note_versions))
        .route("/api/notes/{id}/versions/{rev}", get(sync_note_version_get))
        .route(
            "/api/notes/{id}/versions/{rev}/restore",
            post(sync_note_version_restore),
        )
        .route(
            "/api/kv/{namespace}/{key}",
            put(sync_kv_put).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route(
            "/api/sync/blobs/{sha}",
            get(sync_blob_get)
                .put(sync_blob_put)
                .layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        // ---- 管理面（/console，预置用户登录，docs/19 v5.5）----
        // 壳与静态产物由内嵌资产提供（docs/20 §7.4）；/qx-pair 永久零构建。
        .route("/login", get(crate::assets::serve_index))
        .route("/console", get(crate::assets::serve_index))
        .route("/console/", get(crate::assets::serve_index))
        .route("/console/assets/{*path}", get(crate::assets::serve_asset))
        .route("/console/api/login", post(console_login))
        .route("/console/api/logout", post(console_logout))
        .route("/console/api/me", get(console_me))
        .route("/console/api/overview", get(console_overview))
        .route("/console/api/audit", get(console_audit))
        .route("/console/api/audit.csv", get(console_audit_csv))
        .route("/console/api/devices", get(console_devices))
        .route("/console/api/devices/pair", post(console_pair_issue))
        .route("/console/api/devices/pair/status", get(console_pair_status))
        .route(
            "/console/api/devices/revoke-all",
            post(console_device_revoke_all),
        )
        .route(
            "/console/api/devices/{id}/revoke",
            post(console_device_revoke),
        )
        .route(
            "/console/api/devices/{id}/restore",
            post(console_device_restore),
        )
        .route(
            "/console/api/devices/{id}/rotate",
            post(console_device_rotate),
        )
        .route(
            "/console/api/instances/{id}/disconnect",
            post(console_instance_disconnect),
        )
        .route(
            "/console/api/instances/{id}/rotate",
            post(console_instance_rotate),
        )
        .route(
            "/console/api/devices/{id}/rename",
            post(console_device_rename),
        )
        .route("/console/api/password", post(console_password))
        .route("/console/api/sessions", get(console_sessions))
        .route("/console/api/sessions/{hash}", delete(console_session_kick))
        .route("/console/api/kv", get(console_kv_list))
        .route("/console/api/kv/{namespace}/{key}", get(console_kv_get))
        .route("/console/api/fleet", get(console_fleet))
        // ---- 控制台笔记（docs/34 §3.1：console 是第四个同步客户端，写走同一套 CAS）----
        .route(
            "/console/api/notes",
            get(console_notes_list)
                .post(console_note_create)
                .layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route(
            "/console/api/notes/{id}",
            get(console_note_get)
                .put(console_note_put)
                .delete(console_note_delete)
                .layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route(
            "/console/api/notes/{id}/restore",
            post(console_note_restore),
        )
        // B4 版本历史（console 面）：与设备面同语义，409 带服务端全文。
        .route(
            "/console/api/notes/{id}/versions",
            get(console_note_versions),
        )
        .route(
            "/console/api/notes/{id}/versions/{rev}",
            get(console_note_version_get),
        )
        .route(
            "/console/api/notes/{id}/versions/{rev}/restore",
            post(console_note_version_restore),
        )
        .route(
            "/console/api/blobs",
            post(console_blob_put).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route("/console/api/blobs/{sha}", get(console_blob_get))
        .route("/i/{iid}", get(instance_entry))
        .route("/i/{iid}/", get(instance_entry))
        .route("/i/{iid}/{*rest}", get(instance_deep_entry))
        .fallback(any(proxy))
        .with_state(state)
}

pub async fn serve(listener: tokio::net::TcpListener, state: Arc<EdgeState>) -> Result<(), String> {
    let flusher = state.clone();
    let service = router(state);
    axum::serve(
        listener,
        service.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        spawn_metrics_flusher(flusher);
        futures_util::future::pending::<()>().await
    })
    .await
    .map_err(|cause| cause.to_string())
}

/// 计量落库节奏（docs/20 §4.3）。热路径只往内存里累加，这里每分钟搬一次到
/// SQLite 小时桶——单连接互斥的库里，让每个反代请求写一行会直接变成瓶颈。
/// 进程退出时未落库的计量随内存一起丢：24h 图表少最后一分钟不影响判断。
fn spawn_metrics_flusher(state: Arc<EdgeState>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.tick().await; // 第一次立即返回：不必先空等一分钟。
        loop {
            ticker.tick().await;
            let pending = state.hub.governance().drain_pending();
            if pending.is_empty() {
                continue;
            }
            let bucket = hour_bucket(crate::db::unix_now());
            let rows: Vec<crate::db::MetricRow> = pending
                .into_iter()
                .map(|item| crate::db::MetricRow {
                    bucket,
                    instance_id: item.instance,
                    device_id: item.device.unwrap_or_else(|| "-".to_owned()),
                    class: item.class.as_str().to_owned(),
                    bytes: item.bytes,
                    rejected: item.rejected,
                    shed: item.shed,
                })
                .collect();
            if let Err(cause) = state.hub.db().flush_metrics(&rows) {
                eprintln!("计量落库失败（{cause}）——本分钟计量丢失");
            }
        }
    });
}

// ---- 基础 ----

/// 版本戳（B3 任务1，/healthz 与启动日志同源）：运行时 env QX_COMMIT 优先
/// （部署侧可覆盖），回退编译期 build.rs 注入的 QX_COMMIT_SHA；皆空 → 空串。
pub fn commit_sha() -> String {
    if let Ok(value) = std::env::var("QX_COMMIT") {
        let value = value.trim().to_owned();
        if !value.is_empty() {
            return value;
        }
    }
    option_env!("QX_COMMIT_SHA").unwrap_or("").trim().to_owned()
}

/// 存活探针（无鉴权）：`ok` 或 `ok <commit>`——部署验收的唯一版本判据。
async fn healthz() -> String {
    let sha = commit_sha();
    if sha.is_empty() {
        "ok".to_owned()
    } else {
        format!("ok {sha}")
    }
}

async fn metrics(
    State(state): State<Arc<EdgeState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !peer.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "metrics 仅回环").into_response();
    }
    let mut text = String::new();
    for id in state.hub.online_ids() {
        text.push_str(&format!("qx_instance_online{{id=\"{id}\"}} 1\n"));
    }
    for (instance, class, admitted, rejected, shed, bytes) in
        state.hub.governance().snapshot_counters()
    {
        text.push_str(&format!(
            "qx_class_admitted{{instance=\"{instance}\",class=\"{klass}\"}} {admitted}\n\
             qx_class_rejected{{instance=\"{instance}\",class=\"{klass}\"}} {rejected}\n\
             qx_class_shed{{instance=\"{instance}\",class=\"{klass}\"}} {shed}\n\
             qx_class_bytes{{instance=\"{instance}\",class=\"{klass}\"}} {bytes}\n",
            klass = class.as_str(),
        ));
    }
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        text,
    )
        .into_response()
}

// ---- 统一端点（docs/19 §4.5）----

async fn qx_ws(State(state): State<Arc<EdgeState>>, upgrade: WebSocketUpgrade) -> Response {
    let hub = state.hub.clone();
    upgrade.on_upgrade(move |socket| async move {
        let channels = transport::from_axum_ws(socket);
        hub::run_instance_session(hub, channels).await;
    })
}

// ---- 配对（服务端签发，服务器级；docs/19 §4.4）----

#[derive(Deserialize)]
struct PairSubmit {
    code: String,
    #[serde(default)]
    name: Option<String>,
}

async fn pair_submit(
    State(state): State<Arc<EdgeState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(submit): Json<PairSubmit>,
) -> Response {
    // 爆破限流三键（B3 任务2）：ip 紧桶 / 码指纹紧桶（换 IP 撞同一码也锁）/ 全局闸。
    let ip = client_ip(&headers, &addr, &state.trusted_proxies);
    let ip_key = format!("pair:ip:{ip}");
    let code_key = format!(
        "pair:code:{}",
        &crate::crypto::sha256_hex(submit.code.as_bytes())[..12]
    );
    let global_key = "pair:global".to_owned();
    for key in [&ip_key, &code_key, &global_key] {
        if let Err(retry_after) = state.limiter.check(key) {
            state.hub.db().audit(
                "pair.locked",
                None,
                None,
                &format!("{{\"ip\":\"{ip}\",\"key\":\"{key}\"}}"),
            );
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, HeaderValue::from(retry_after))],
                Json(json!({ "error": "尝试过于频繁" })),
            )
                .into_response();
        }
    }
    let name = submit
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("手机");
    match state.hub.redeem_pair(&submit.code, name) {
        Ok((device_id, token)) => {
            for key in [&ip_key, &code_key, &global_key] {
                state.limiter.pass(key);
            }
            state
                .hub
                .db()
                .audit("pair.submit_ok", None, Some(&device_id), "{}");
            Json(json!({ "deviceId": device_id, "token": token })).into_response()
        }
        Err(reason) => {
            state.limiter.fail(&ip_key);
            state.limiter.fail(&code_key);
            state.limiter.fail_n(&global_key, ATTEMPT_GLOBAL_MAX_FAILS);
            state.hub.db().audit(
                "pair.submit_fail",
                None,
                None,
                &format!("{{\"ip\":\"{ip}\"}}"),
            );
            (StatusCode::FORBIDDEN, Json(json!({ "error": reason }))).into_response()
        }
    }
}

async fn pair_page(Query(params): Query<std::collections::HashMap<String, String>>) -> Response {
    let code = params.get("code").cloned().unwrap_or_default();
    axum::response::Html(pair_html(&code)).into_response()
}

/// 手机会话入口：POST {token, iid?} → 校验设备 token → 换 HttpOnly Cookie。
/// 配对页/舰队页在 JS 里调用——token 从不进 URL（避免泄漏进日志/Referer）。
async fn device_enter(
    State(state): State<Arc<EdgeState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Some(token) = body.get("token").and_then(|value| value.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "token 必填" })),
        )
            .into_response();
    };
    // 双键限流（B3 任务2）：ip 紧桶 + token 指纹紧桶（换 IP 撞同一 token 也锁）。
    let ip = client_ip(&headers, &addr, &state.trusted_proxies);
    let ip_key = format!("enter:ip:{ip}");
    let tok_key = format!(
        "enter:tok:{}",
        &crate::crypto::sha256_hex(token.as_bytes())[..12]
    );
    for key in [&ip_key, &tok_key] {
        if let Err(retry_after) = state.limiter.check(key) {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, HeaderValue::from(retry_after))],
                Json(json!({ "error": "尝试过于频繁" })),
            )
                .into_response();
        }
    }
    let iid = body
        .get("iid")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    match state.hub.db().device_auth(token) {
        Some(device) => {
            state.limiter.pass(&ip_key);
            state.limiter.pass(&tok_key);
            state.hub.db().touch_device(&device.id);
            state
                .hub
                .db()
                .audit("device.enter", None, Some(&device.id), "{}");
            let secure = if state.public_proto == "https" {
                "; Secure"
            } else {
                ""
            };
            let mut cookies = vec![format!(
                "qx_token={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=15552000{secure}"
            )];
            if !iid.is_empty() {
                cookies.push(format!(
                    "qx_iid={iid}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000{secure}"
                ));
            }
            let mut response = Json(json!({ "ok": true, "deviceId": device.id })).into_response();
            for cookie in cookies {
                response.headers_mut().append(
                    header::SET_COOKIE,
                    HeaderValue::from_str(&cookie).expect("enter cookie 构造"),
                );
            }
            response
        }
        None => {
            state.limiter.fail(&ip_key);
            state.limiter.fail(&tok_key);
            state.hub.db().audit(
                "device.enter_fail",
                None,
                None,
                &format!("{{\"ip\":\"{ip}\"}}"),
            );
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "无效设备凭据" })),
            )
                .into_response()
        }
    }
}

// ---- 舰队（HTTP 投影 = fleet.get，docs/19 §4.5）----

fn device_auth(state: &EdgeState, headers: &HeaderMap, query: &str) -> Option<DeviceRow> {
    let token = cookie_value(headers, "qx_token")
        .or_else(|| query_param(query, "token").map(str::to_owned))
        .unwrap_or_default();
    if token.is_empty() {
        return None;
    }
    state.hub.db().device_auth(&token)
}

async fn fleet_api(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(device) = device_auth(&state, &headers, &query) else {
        return (StatusCode::UNAUTHORIZED, "未配对").into_response();
    };
    state.hub.db().touch_device(&device.id);
    Json(json!({ "instances": state.hub.fleet() })).into_response()
}

async fn fleet_page() -> Response {
    axum::response::Html(FLEET_HTML).into_response()
}

// ---- 同步（R4 共享数据面：手机/PC 直连 HTTP，不走 /i/{iid} 反代）----

/// 同步入口统一鉴权：设备凭据（cookie `qx_token` / `?token=`，fleet 同款）或
/// `Authorization: Bearer <instance_token>`（PC↔服务器直连）。返回 (subject, 是否设备)；
/// 设备命中顺带 touch；实例命中在 token_subject 里刷 last_seen_at。
fn sync_subject(state: &EdgeState, headers: &HeaderMap, query: &str) -> Option<(String, bool)> {
    if let Some(device) = device_auth(state, headers, query) {
        state.hub.db().touch_device(&device.id);
        return Some((device.id, true));
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if bearer.is_empty() {
        return None;
    }
    state
        .hub
        .db()
        .token_subject(bearer)
        .map(|subject| (subject, false))
}

fn sync_unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "无效设备凭据" })),
    )
        .into_response()
}

/// 路径上的 sha256：64 位十六进制（blob 键统一小写，大小写不符按 404 处理）。
fn sha256_path(sha: &str) -> bool {
    sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// GET /api/sync/changes?cursor=&limit= —— cursor 之后至多 limit（默认 100，1-500）条。
/// 返回 `{ cursor, changes: [...] }`；cursor 传客户端上次消费到的值（首次 0）。
async fn sync_changes_api(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(_subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    let cursor = query_param(&query, "cursor")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let limit = query_param(&query, "limit")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    match state.hub.db().sync_changes(cursor, limit) {
        Ok(changes) => {
            let next = changes.last().map(|c| c.cursor).unwrap_or(cursor);
            let items: Vec<serde_json::Value> = changes.iter().map(change_json).collect();
            Json(json!({ "cursor": next, "changes": items })).into_response()
        }
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// 增量行 → JSON：正文按 UTF-8 内联（超限/墓碑为 null，走 blob 指纹）。
/// note 带列表元数据（title/tags/mtimeMs），kv 带 namespace。
/// tags 统一下发 JSON 数组（B1 契约）：库里是 JSON 文本，经 db::tags_array 归一，
/// 旧字符串存储兼容；PC 端 remote_tags 数组/字符串双兼容，不破坏既有客户端。
fn change_json(change: &crate::db::SyncChange) -> serde_json::Value {
    let content = change
        .content
        .as_deref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok().map(str::to_owned));
    if change.kind == "note" {
        json!({
            "cursor": change.cursor,
            "kind": change.kind,
            "id": change.key,
            "rev": change.rev,
            "deleted": change.deleted,
            "updatedAt": change.updated_at,
            "title": change.title,
            "tags": crate::db::tags_array(&change.tags),
            "folder": change.folder,
            "pinned": change.pinned,
            "mtimeMs": change.mtime_ms,
            "size": change.size,
            "contentHash": change.content_hash,
            "content": content,
            "purged": change.purged,
        })
    } else {
        json!({
            "cursor": change.cursor,
            "kind": change.kind,
            "namespace": change.namespace,
            "key": change.key,
            "rev": change.rev,
            "deleted": change.deleted,
            "updatedAt": change.updated_at,
            "size": change.size,
            "contentHash": change.content_hash,
            "content": content,
        })
    }
}

/// PUT /api/sync 成功后的审计来源（设备走 device_id，实例走 instance_id）。
fn sync_audit(state: &EdgeState, subject: &(String, bool), event: &str, detail: serde_json::Value) {
    let (subject_id, is_device) = subject;
    let (instance_id, device_id) = if *is_device {
        (None, Some(subject_id.as_str()))
    } else {
        (Some(subject_id.as_str()), None)
    };
    state
        .hub
        .db()
        .audit(event, instance_id, device_id, &detail.to_string());
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NotePutBody {
    base_rev: i64,
    title: String,
    tags: Vec<String>,
    folder: String,
    pinned: bool,
    body: String,
    deleted: bool,
    mtime_ms: Option<i64>,
}

/// PUT /api/notes/{id} —— CAS 写。200 `{rev, updatedAt}` / 409
/// `{error:"conflict", current:{rev, updatedAt, contentHash}}`。
async fn sync_note_put(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(payload): Json<NotePutBody>,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    let id = id.trim();
    if id.is_empty() || id.len() > 128 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "id 必填且 ≤ 128 字符" })),
        )
            .into_response();
    }
    let tags = serde_json::to_string(&payload.tags).unwrap_or_else(|_| "[]".into());
    match state.hub.db().note_put(
        id,
        payload.base_rev,
        &payload.title,
        &tags,
        &payload.folder,
        payload.pinned,
        payload.body.as_bytes(),
        payload.deleted,
        payload.mtime_ms,
        &subject.0,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            sync_audit(
                &state,
                &subject,
                "sync.note_put",
                json!({ "id": id, "rev": rev }),
            );
            Json(json!({ "rev": rev, "updatedAt": updated_at })).into_response()
        }
        Ok(crate::db::SyncWrite::Conflict {
            rev,
            updated_at,
            content_hash,
        }) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "conflict",
                "current": { "rev": rev, "updatedAt": updated_at, "contentHash": content_hash }
            })),
        )
            .into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

// ---- B4 设备面笔记读/删/版本（与 console 面同语义，鉴权走 sync_subject）----

/// 列表行 JSON（console 与设备面共用）：不带正文；folder/pinned 为 B4 契约字段。
fn note_summary_json(row: &crate::db::NoteRow) -> serde_json::Value {
    json!({
        "id": row.id,
        "rev": row.rev,
        "deleted": row.deleted,
        "title": row.title,
        "tags": crate::db::tags_array(&row.tags),
        "folder": row.folder,
        "pinned": row.pinned,
        "mtimeMs": row.mtime_ms,
        "size": row.size,
        "updatedAt": row.updated_at,
    })
}

/// 快照行 JSON：createdAt 为 Unix 秒（与 updatedAt 同口径）；列表不带正文，
/// 单版（with_content）物化 content（UTF-8，非文本/缺失为 null）。pinned 不入
/// 快照（restore 保留笔记当前置顶态）。
fn version_json(ver: &crate::db::NoteVersion, with_content: bool) -> serde_json::Value {
    let mut out = json!({
        "rev": ver.rev,
        "title": ver.title,
        "tags": crate::db::tags_array(&ver.tags),
        "folder": ver.folder,
        "contentHash": ver.content_hash,
        "createdAt": ver.created_at,
    });
    if with_content {
        let content = ver
            .content
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok().map(str::to_owned));
        out["content"] = json!(content);
    }
    out
}

/// 设备面 409（与 sync_note_put 同形状：current 不带全文）。
fn sync_conflict(rev: i64, updated_at: i64, content_hash: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "conflict",
            "current": { "rev": rev, "updatedAt": updated_at, "contentHash": content_hash }
        })),
    )
        .into_response()
}

/// GET /api/notes —— 设备面列表：q/tag/folder/includeDeleted 透传 note_list
/// （folder 前缀过滤含子文件夹；pinned DESC + mtime DESC 排序），folders 为
/// 现存文件夹全集（客户端建文件夹树）。
async fn sync_notes_list(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let query = query.unwrap_or_default();
    if sync_subject(&state, &headers, &query).is_none() {
        return sync_unauthorized();
    }
    let q = params.get("q").map(String::as_str).unwrap_or("");
    let tag = params.get("tag").map(String::as_str).unwrap_or("");
    let folder = params.get("folder").map(String::as_str).unwrap_or("");
    let include_deleted = matches!(
        params.get("includeDeleted").map(String::as_str),
        Some("1") | Some("true")
    );
    let db = state.hub.db();
    let result = db
        .note_list(q, tag, folder, include_deleted, 500)
        .and_then(|rows| {
            db.note_folders(include_deleted)
                .map(|folders| (rows, folders))
        });
    match result {
        Ok((rows, folders)) => {
            let notes: Vec<serde_json::Value> = rows.iter().map(note_summary_json).collect();
            Json(json!({ "notes": notes, "folders": folders })).into_response()
        }
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /api/notes/{id} —— 设备面单篇全文（形状同 console note_json）。
async fn sync_note_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let query = query.unwrap_or_default();
    if sync_subject(&state, &headers, &query).is_none() {
        return sync_unauthorized();
    }
    match state.hub.db().note_get(&id) {
        Ok(Some(row)) => Json(note_json(&row)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "笔记不存在" })),
        )
            .into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// DELETE /api/notes/{id} —— 默认软删墓碑（同 console 语义，正文保留供恢复）；
/// ?hard=1 真删 notes 行+快照+孤儿 blob，change_log 出 purged 墓碑。
async fn sync_note_delete(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    let hard = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(k, v)| k == "hard" && (v == "1" || v == "true"));
    let db = state.hub.db();
    if hard {
        return match db.note_hard_delete(&id, &subject.0) {
            Ok(true) => {
                sync_audit(
                    &state,
                    &subject,
                    "sync.note_hard_delete",
                    json!({ "id": id }),
                );
                Json(json!({ "ok": true })).into_response()
            }
            Ok(false) => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response(),
            Err(cause) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response(),
        };
    }
    let row = match db.note_get(&id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response()
        }
        Err(cause) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response()
        }
    };
    if row.deleted {
        return Json(json!({ "ok": true, "rev": row.rev, "updatedAt": row.updated_at }))
            .into_response();
    }
    match db.note_put(
        &id,
        row.rev,
        &row.title,
        &row.tags,
        &row.folder,
        row.pinned,
        b"",
        true,
        Some(row.mtime_ms),
        &subject.0,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            sync_audit(
                &state,
                &subject,
                "sync.note_delete",
                json!({ "id": id, "rev": rev }),
            );
            Json(json!({ "ok": true, "rev": rev, "updatedAt": updated_at })).into_response()
        }
        Ok(crate::db::SyncWrite::Conflict {
            rev,
            updated_at,
            content_hash,
        }) => sync_conflict(rev, updated_at, &content_hash),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /api/notes/{id}/versions —— 快照列表（rev 降序，不带正文）。
async fn sync_note_versions(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let query = query.unwrap_or_default();
    if sync_subject(&state, &headers, &query).is_none() {
        return sync_unauthorized();
    }
    let db = state.hub.db();
    match db.note_get(&id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response()
        }
        Err(cause) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response()
        }
    }
    match db.note_versions(&id) {
        Ok(versions) => {
            let items: Vec<serde_json::Value> =
                versions.iter().map(|v| version_json(v, false)).collect();
            Json(json!({ "versions": items })).into_response()
        }
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /api/notes/{id}/versions/{rev} —— 单版全文（版本对照）。
async fn sync_note_version_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path((id, rev)): axum::extract::Path<(String, String)>,
) -> Response {
    let query = query.unwrap_or_default();
    if sync_subject(&state, &headers, &query).is_none() {
        return sync_unauthorized();
    }
    let Ok(rev) = rev.parse::<i64>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "rev 必须是整数" })),
        )
            .into_response();
    };
    match state.hub.db().note_version_get(&id, rev) {
        Ok(Some(ver)) => Json(version_json(&ver, true)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "版本不存在" })),
        )
            .into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// restore 失败分类（双面共用核心，HTTP 形状各面自定）。
enum RestoreFail {
    NotFound,
    VersionNotFound,
    Conflict {
        rev: i64,
        updated_at: i64,
        content_hash: String,
    },
    Db(String),
}

/// 版本恢复核心（B4 契约3）：把目标版内容作为新一次 put（rev+1）。
/// base_rev 非 None 且 ≠ 当前 rev → Conflict（双面 409 语义同各自 note_put）。
/// title/tags/folder 取快照，pinned 保留当前值，mtime 刷新，deleted=false
/// （墓碑笔记借此复活）。成功进 change_log，同步端随增量收敛。
fn note_restore_version(
    state: &EdgeState,
    id: &str,
    rev: i64,
    base_rev: Option<i64>,
    updated_by: &str,
) -> Result<(i64, i64), RestoreFail> {
    let db = state.hub.db();
    let row = db.note_get(id).map_err(RestoreFail::Db)?;
    let Some(row) = row else {
        return Err(RestoreFail::NotFound);
    };
    let ver = db.note_version_get(id, rev).map_err(RestoreFail::Db)?;
    let Some(ver) = ver else {
        return Err(RestoreFail::VersionNotFound);
    };
    if let Some(base) = base_rev {
        if base != row.rev {
            return Err(RestoreFail::Conflict {
                rev: row.rev,
                updated_at: row.updated_at,
                content_hash: row.content_hash.clone(),
            });
        }
    }
    let body = ver.content.unwrap_or_default();
    match db
        .note_put(
            id,
            row.rev,
            &ver.title,
            &ver.tags,
            &ver.folder,
            row.pinned,
            &body,
            false,
            None,
            updated_by,
        )
        .map_err(RestoreFail::Db)?
    {
        crate::db::SyncWrite::Applied { rev, updated_at } => Ok((rev, updated_at)),
        crate::db::SyncWrite::Conflict {
            rev,
            updated_at,
            content_hash,
        } => Err(RestoreFail::Conflict {
            rev,
            updated_at,
            content_hash,
        }),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RestoreBody {
    base_rev: Option<i64>,
}

/// POST /api/notes/{id}/versions/{rev}/restore —— body {baseRev} 可省略（空体容忍）；
/// 200 {rev, updatedAt} / 409 同 sync_note_put（current 不带全文）。
async fn sync_note_version_restore(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path((id, rev)): axum::extract::Path<(String, String)>,
    body: Bytes,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    let Ok(rev) = rev.parse::<i64>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "rev 必须是整数" })),
        )
            .into_response();
    };
    // 空体 = 省略 CAS 预检；非空必须是合法 JSON（Option<Json> 对空体+json 头会 400）。
    let base_rev = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<RestoreBody>(&body) {
            Ok(parsed) => parsed.base_rev,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "请求体不是合法 JSON" })),
                )
                    .into_response();
            }
        }
    };
    match note_restore_version(&state, &id, rev, base_rev, &subject.0) {
        Ok((new_rev, updated_at)) => {
            sync_audit(
                &state,
                &subject,
                "sync.note_version_restore",
                json!({ "id": id, "fromRev": rev, "rev": new_rev }),
            );
            Json(json!({ "rev": new_rev, "updatedAt": updated_at })).into_response()
        }
        Err(RestoreFail::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "笔记不存在" })),
        )
            .into_response(),
        Err(RestoreFail::VersionNotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "版本不存在" })),
        )
            .into_response(),
        Err(RestoreFail::Conflict {
            rev,
            updated_at,
            content_hash,
        }) => sync_conflict(rev, updated_at, &content_hash),
        Err(RestoreFail::Db(cause)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct KvPutBody {
    base_rev: i64,
    value: Option<serde_json::Value>,
    deleted: bool,
}

/// PUT /api/kv/{namespace}/{key} —— 配置/元数据 CAS 写（全局规则、skills manifest 走这里）。
/// value 为任意 JSON；删除带 `deleted=true`（value 可省）。namespace 约束：
/// 非空 ≤64 字符，字母数字与 `. _ -`（白名单语义在客户端配置，服务端只挡明显误用）。
async fn sync_kv_put(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path((namespace, key)): axum::extract::Path<(String, String)>,
    Json(payload): Json<KvPutBody>,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    let namespace = namespace.trim();
    let key = key.trim();
    let namespace_ok = !namespace.is_empty()
        && namespace.len() <= 64
        && namespace
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !namespace_ok || key.is_empty() || key.len() > 512 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "namespace/key 非法" })),
        )
            .into_response();
    }
    // 命名空间白名单（B3 任务3，docs/19 契约四族）：白名单外 fail-closed。
    if !crate::db::kv_namespace_allowed(namespace) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "命名空间不在同步白名单" })),
        )
            .into_response();
    }
    if !payload.deleted && payload.value.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "value 必填（删除请带 deleted=true）" })),
        )
            .into_response();
    }
    let value = match payload.value.as_ref().map(serde_json::to_vec) {
        Some(Ok(bytes)) => Some(bytes),
        Some(Err(cause)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("value 序列化失败：{cause}") })),
            )
                .into_response()
        }
        None => None,
    };
    let stored = if payload.deleted {
        None
    } else {
        value.as_deref()
    };
    match state.hub.db().kv_put(
        namespace,
        key,
        payload.base_rev,
        stored,
        payload.deleted,
        &subject.0,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            sync_audit(
                &state,
                &subject,
                "sync.kv_put",
                json!({ "namespace": namespace, "key": key, "rev": rev }),
            );
            Json(json!({ "rev": rev, "updatedAt": updated_at })).into_response()
        }
        Ok(crate::db::SyncWrite::Conflict {
            rev,
            updated_at,
            content_hash,
        }) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "conflict",
                "current": { "rev": rev, "updatedAt": updated_at, "contentHash": content_hash }
            })),
        )
            .into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /api/sync/blobs/{sha256} —— 内容寻址大件（正文超限/技能差量包）。
async fn sync_blob_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(sha): axum::extract::Path<String>,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(_subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    if !sha256_path(&sha) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "sha256 必须是 64 位十六进制" })),
        )
            .into_response();
    }
    match state.hub.db().blob_get(&sha) {
        Ok(Some(content)) => (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            content,
        )
            .into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "无此 blob" }))).into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// PUT /api/sync/blobs/{sha256} —— 预上传大件（sha256 必须与内容一致，同 hash 幂等）。
/// 通用通道：>256KiB 笔记正文/技能差量包也走这里，默认不做内容类型门槛。
/// B4：?image=1 启用图片魔数校验（png/jpeg/gif/webp，拒 SVG/文本/空 → 400），
/// 与 console 图片上传同门槛；图片客户端应带此旗标。
async fn sync_blob_put(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(sha): axum::extract::Path<String>,
    body: Bytes,
) -> Response {
    let query = query.unwrap_or_default();
    let Some(subject) = sync_subject(&state, &headers, &query) else {
        return sync_unauthorized();
    };
    if !sha256_path(&sha) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "sha256 必须是 64 位十六进制" })),
        )
            .into_response();
    }
    let image_mode = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(k, v)| k == "image" && (v == "1" || v == "true"));
    if image_mode && image_mime(&body).is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "仅支持 png/jpeg/gif/webp 图片" })),
        )
            .into_response();
    }
    match state.hub.db().blob_put(&sha, &body) {
        Ok(()) => {
            sync_audit(
                &state,
                &subject,
                "sync.blob_put",
                json!({ "sha256": sha, "size": body.len() }),
            );
            Json(json!({ "ok": true })).into_response()
        }
        Err(cause) => (StatusCode::BAD_REQUEST, Json(json!({ "error": cause }))).into_response(),
    }
}

// ---- 管理面（/console）：预置用户登录 → 会话 Cookie → 舰队/设备治理 ----

/// 从 Cookie 取会话并校验；有效返回 user_id。
fn session_auth(state: &EdgeState, headers: &HeaderMap) -> Option<String> {
    let token = cookie_value(headers, "qx_session")?;
    state.hub.db().validate_session(&token)
}

/// 客户端 IP 信任链（B3 任务2，docs/33 S-P0-4）：
/// - 对端非受信（回环 ∪ trusted_proxies）→ 完全忽略 XFF，直接用 peer；
/// - 对端受信 → 从 XFF **最右**往左取第一个未受信段（append 语义下最左段可被客户端伪造）；
/// - XFF 缺失 / 任一段非法 / 全段受信 → 回落 peer。
///   所有限流键与审计 IP 共用这一个结果。
fn client_ip(headers: &HeaderMap, addr: &SocketAddr, trusted: &[(IpAddr, u8)]) -> String {
    let peer = canonical_ip(addr.ip());
    if !ip_trusted(peer, trusted) {
        return peer.to_string();
    }
    let Some(forwarded) = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
    else {
        return peer.to_string();
    };
    for segment in forwarded.rsplit(',') {
        let Ok(ip) = segment.trim().parse::<IpAddr>() else {
            return peer.to_string();
        };
        let ip = canonical_ip(ip);
        if !ip_trusted(ip, trusted) {
            return ip.to_string();
        }
    }
    peer.to_string()
}

/// IPv4-mapped IPv6（::ffff:a.b.c.d）归一为 V4，双栈监听下回环判定才不漏。
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn ip_trusted(ip: IpAddr, trusted: &[(IpAddr, u8)]) -> bool {
    ip.is_loopback()
        || trusted
            .iter()
            .any(|(net, prefix)| ip_in_net(ip, *net, *prefix))
}

fn ip_in_net(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    fn masked_v4(ip: std::net::Ipv4Addr, prefix: u8) -> u32 {
        let bits = u32::from(ip);
        if prefix == 0 {
            return 0;
        }
        bits & (u32::MAX << (32 - prefix.min(32)))
    }
    fn masked_v6(ip: std::net::Ipv6Addr, prefix: u8) -> u128 {
        let bits = u128::from(ip);
        if prefix == 0 {
            return 0;
        }
        bits & (u128::MAX << (128 - prefix.min(128)))
    }
    match (canonical_ip(ip), canonical_ip(net)) {
        (IpAddr::V4(a), IpAddr::V4(b)) => masked_v4(a, prefix) == masked_v4(b, prefix),
        (IpAddr::V6(a), IpAddr::V6(b)) => masked_v6(a, prefix) == masked_v6(b, prefix),
        _ => false,
    }
}

/// 解析受信代理网段列表（env QX_TRUSTED_PROXIES，逗号分隔 CIDR 或裸 IP；默认空）。
/// 非法条目跳过——配置错误不应让服务起不来，但也不会误扩信任面。
pub fn parse_trusted_proxies(spec: &str) -> Vec<(IpAddr, u8)> {
    spec.split(',')
        .filter_map(|entry| {
            let entry = entry.trim();
            if entry.is_empty() {
                return None;
            }
            let (addr, prefix) = match entry.split_once('/') {
                Some((addr, prefix)) => (addr, prefix.parse::<u8>().ok()?),
                None => (entry, if entry.contains(':') { 128 } else { 32 }),
            };
            let ip = canonical_ip(addr.parse::<IpAddr>().ok()?);
            let max = if ip.is_ipv4() { 32 } else { 128 };
            if prefix > max {
                return None;
            }
            Some((ip, prefix))
        })
        .collect()
}

async fn console_login(
    State(state): State<Arc<EdgeState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    // 兼容 {username,password} 形状（显式取字段，避免 struct 里 serde 别名噪音）。
    let username = body
        .get("username")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .trim()
        .to_owned();
    let password = body
        .get("password")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_owned();
    if username.is_empty() || password.is_empty() {
        return (StatusCode::BAD_REQUEST, "用户名与密码必填").into_response();
    }
    let ip = client_ip(&headers, &addr, &state.trusted_proxies);
    let ip_key = format!("login-ip:{ip}");
    let user_key = format!("login-user:{username}");
    // IP 与用户名任一锁定都拒绝（防换单 IP 绕过 / 换用户名打同一用户）。
    for key in [&ip_key, &user_key] {
        if let Err(retry_after) = state.limiter.check(key) {
            state.hub.db().audit(
                "login.locked",
                None,
                None,
                &format!("{{\"key\":\"{key}\"}}"),
            );
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, HeaderValue::from(retry_after))],
                "尝试过于频繁，请稍后再试",
            )
                .into_response();
        }
    }
    match state.hub.db().verify_login(&username, &password) {
        Some(user_id) => {
            state.limiter.pass(&ip_key);
            state.limiter.pass(&user_key);
            state.hub.db().audit(
                "login.ok",
                None,
                None,
                &format!("{{\"name\":\"{username}\",\"ip\":\"{ip}\"}}"),
            );
            let token = state.hub.db().create_session(&user_id, &ip);
            let secure = if state.public_proto == "https" {
                "; Secure"
            } else {
                ""
            };
            let cookie = format!(
                "qx_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{secure}"
            );
            (
                StatusCode::OK,
                [(
                    header::SET_COOKIE,
                    HeaderValue::from_str(&cookie).expect("会话 cookie 构造"),
                )],
                Json(json!({ "ok": true, "username": username })),
            )
                .into_response()
        }
        None => {
            // ip 桶紧（5 次）、用户名桶宽（20 次）：NAT 共享出口不互相误伤。
            state.limiter.fail(&ip_key);
            state.limiter.fail_n(&user_key, ATTEMPT_USER_MAX_FAILS);
            state.hub.db().audit(
                "login.fail",
                None,
                None,
                &format!("{{\"name\":\"{username}\",\"ip\":\"{ip}\"}}"),
            );
            // 统一话术：不泄露账号存在性。
            (StatusCode::UNAUTHORIZED, "用户名或密码不正确").into_response()
        }
    }
}

async fn console_logout(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_value(&headers, "qx_session") {
        state.hub.db().delete_session(&token);
    }
    let clear = "qx_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0";
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            HeaderValue::from_str(clear).expect("清 cookie 构造"),
        )],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn console_me(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    match session_auth(&state, &headers) {
        Some(user_id) => {
            let username = state
                .hub
                .db()
                .users()
                .into_iter()
                .find(|(id, _, _)| *id == user_id)
                .map(|(_, name, _)| name);
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "username": username })),
            )
                .into_response()
        }
        None => (StatusCode::UNAUTHORIZED, "未登录").into_response(),
    }
}

/// 小时桶起点（本地时区的自然小时，对齐 SQLite 里的 bucket 列）。
fn hour_bucket(at: i64) -> i64 {
    at.div_euclid(3600) * 3600
}

/// 24 根柱子的窗口起点：把**当前这一小时**算进去，一路数回 23 小时前。
///
/// 早先写成 `hour_bucket(now - 24*3600)` 配 `0..24` 的偏移，窗口实际是
/// [now-24h, now-1h]——正在写的那个小时桶正好落在窗外。于是刚部署完、
/// 库里已有真实流量时，控制台的 24h 曲线与 bytes24h 全是 0，要等下一个
/// 整点才「突然」冒出来。
///
/// 起点按整点对齐而不是「24 小时前那一刻」，两者在 3 秒轮询下看不出差别，
/// 但对齐后每根柱子都有稳定的含义。
fn traffic_window_start(now: i64) -> i64 {
    hour_bucket(now) - 23 * 3600
}

/// 设备页一次给全（docs/20 §4.2 的「一个事实只出现一次」）：会话、24h 流量、
/// 占配额、凭据都在这一个响应里——3 秒轮询下拆成多个端点没有理由。
async fn console_devices(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let db = state.hub.db();
    let since_bucket = traffic_window_start(crate::db::unix_now());
    let total: i64 = db.device_bytes_24h(since_bucket).values().sum();
    let fleet: std::collections::HashMap<String, String> = state
        .hub
        .fleet()
        .into_iter()
        .map(|item| (item.id, item.name))
        .collect();
    let live = state.hub.governance().live_sessions();

    let devices: Vec<serde_json::Value> = db
        .device_rows()
        .into_iter()
        .map(|row| {
            // 桶形：24 项按「距今第几小时」摆位，缺桶补 0（不跳格）。
            let shape = dense_24(&db.device_traffic_24h(&row.id, since_bucket), since_bucket);
            let bytes24h: i64 = shape.iter().sum();
            let sessions: Vec<serde_json::Value> = live
                .iter()
                .filter(|session| session.device.as_deref() == Some(row.id.as_str()))
                .map(|session| {
                    json!({
                        "instanceId": session.instance,
                        "instanceName": fleet.get(&session.instance).cloned().unwrap_or_else(|| session.instance.clone()),
                        "class": session.class.as_str(),
                        "seconds": session.seconds,
                        "bytesPerSec": session.bytes.checked_div(session.seconds.max(1)).unwrap_or(0),
                    })
                })
                .collect();
            json!({
                "id": row.id,
                "name": row.name,
                "createdAt": row.created_at,
                "lastSeenAt": row.last_seen_at,
                "revoked": row.revoked,
                "lastIp": row.last_ip,
                "bytes24h": bytes24h,
                "share": if total > 0 { bytes24h as f64 / total as f64 } else { 0.0 },
                "shape": shape,
                "sessions": sessions,
                "credential": {
                    "hint": row.credential_hint.unwrap_or_else(|| "—".to_owned()),
                    "issuedAt": row.credential_issued_at,
                    "expiresAt": row.credential_expires_at,
                },
            })
        })
        .collect();
    Json(json!({ "devices": devices })).into_response()
}

/// 把稀疏的 (bucket, bytes) 摊成连续 24 根柱子（从旧到新）。
fn dense_24(rows: &[(i64, i64)], since_bucket: i64) -> Vec<i64> {
    let mut map: std::collections::HashMap<i64, i64> = rows.iter().copied().collect();
    (0..24)
        .map(|offset| map.remove(&(since_bucket + offset * 3600)).unwrap_or(0))
        .collect()
}

async fn console_pair_issue(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    match state.hub.db().create_pair_code("console") {
        Ok((code, expires_at)) => {
            // 审计由 create_pair_code 自己写（detail 带 via=console），路由不再补一条。
            let pair_url = format!(
                "{}://{}/qx-pair?code={code}",
                state.public_proto, state.public_host
            );
            Json(json!({ "code": code, "expiresAt": expires_at, "pairUrl": pair_url }))
                .into_response()
        }
        Err(cause) => (StatusCode::INTERNAL_SERVER_ERROR, cause).into_response(),
    }
}

/// 配对弹层的状态机（docs/20 §4.4）：pending → used → expired 全部由库里那
/// 一条码记录推导，前端不自己猜——重开页面也不会判错。
async fn console_pair_status(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let Some(code) = params.get("code").map(String::as_str) else {
        return (StatusCode::BAD_REQUEST, "code 必填").into_response();
    };
    use crate::db::PairState;
    let body = match state.hub.db().pair_state(code) {
        PairState::Pending { expires_at } => json!({
            "status": "pending",
            "deviceName": serde_json::Value::Null,
            "expiresAt": expires_at,
        }),
        PairState::Used { device_name } => json!({
            "status": "used",
            "deviceName": device_name,
            "expiresAt": crate::db::unix_now(),
        }),
        PairState::Expired => json!({
            "status": "expired",
            "deviceName": serde_json::Value::Null,
            "expiresAt": crate::db::unix_now(),
        }),
        PairState::Unknown => {
            return (StatusCode::NOT_FOUND, "配对码不存在").into_response();
        }
    };
    Json(body).into_response()
}

/// 吊销单台设备。只翻标志位，因此「撤销」在实现上成立（docs/20 §4.4）。
async fn console_device_revoke(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    match state.hub.db().revoke_device(&id, "console") {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(cause) => (StatusCode::NOT_FOUND, cause).into_response(),
    }
}

/// 恢复设备（撤销的逆操作，语义上同一个标志位）。
async fn console_device_restore(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    match state.hub.db().restore_device(&id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(cause) => (StatusCode::NOT_FOUND, cause).into_response(),
    }
}

/// 批量吊销：不可撤销，所以前端不给撤销按钮，只给红色常驻条（docs/20 §4.10）。
async fn console_device_revoke_all(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    match state.hub.db().revoke_all_devices() {
        Ok(revoked) => Json(json!({ "revoked": revoked })).into_response(),
        Err(cause) => (StatusCode::INTERNAL_SERVER_ERROR, cause).into_response(),
    }
}

/// 轮换设备凭据：新明文只在这里回一次，库里仍只存哈希。
async fn console_device_rotate(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    match state.hub.db().rotate_device_token(&id) {
        Ok((token, issued_at, expires_at)) => Json(json!({
            // token 只此一次可见：前端展示后就不再有第二次机会。
            "token": token,
            "hint": crate::db::credential_hint(&token),
            "issuedAt": issued_at,
            "expiresAt": expires_at,
        }))
        .into_response(),
        Err(cause) => (StatusCode::NOT_FOUND, cause).into_response(),
    }
}

async fn console_fleet(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    Json(json!({ "instances": state.hub.fleet() })).into_response()
}

/// 断开实例连接（docs/34 §3 设备治理 P0）：击杀会话 + 关隧道，与抢占同机制。
/// 断开不是吊销——凭据仍有效，客户端可能自动重连，所以前端必须二次确认。
async fn console_instance_disconnect(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    if !state.hub.disconnect_instance(&id) {
        return (StatusCode::NOT_FOUND, "实例不在线").into_response();
    }
    state.hub.db().audit(
        "instance.disconnect",
        Some(&id),
        None,
        "{\"via\":\"console\"}",
    );
    Json(json!({ "ok": true })).into_response()
}

/// 实例令牌轮换（B3 任务4）：可选 ttlDays（正整数；缺省 = 不过期）。
/// 轮换后立即断开旧连接——旧凭据的隧道不该继续活着。明文只回这一次。
async fn console_instance_rotate(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    body: Option<Json<serde_json::Value>>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let ttl_days = body
        .as_ref()
        .and_then(|Json(value)| value.get("ttlDays"))
        .and_then(|value| value.as_i64());
    if let Some(days) = ttl_days {
        if days <= 0 {
            return (StatusCode::BAD_REQUEST, "ttlDays 需为正整数").into_response();
        }
    }
    match state
        .hub
        .db()
        .rotate_instance_token(&id, ttl_days.map(|days| days * 86400))
    {
        Ok(token) => {
            state.hub.disconnect_instance(&id);
            let expires_at = state
                .hub
                .db()
                .instances()
                .into_iter()
                .find(|row| row.id == id)
                .and_then(|row| row.expires_at);
            Json(json!({ "token": token, "expiresAt": expires_at })).into_response()
        }
        Err(reason) => (StatusCode::NOT_FOUND, reason).into_response(),
    }
}

/// 设备改名（B3 任务3）：只动显示名，不动凭据与身份。
async fn console_device_rename(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let name = body
        .get("name")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .unwrap_or("");
    if name.is_empty() || name.chars().count() > 64 {
        return (StatusCode::BAD_REQUEST, "名称需为 1-64 字").into_response();
    }
    match state.hub.db().rename_device(&id, name) {
        Ok(()) => {
            state.hub.db().audit(
                "device.rename",
                None,
                Some(&id),
                &format!("{{\"name\":{}}}", json!(name)),
            );
            Json(json!({ "ok": true })).into_response()
        }
        Err(reason) => (StatusCode::NOT_FOUND, reason).into_response(),
    }
}

/// 改口令（B3 任务3 设置页）：验旧密码 → 改密（清全部会话）→ 为当前浏览器重建会话。
async fn console_password(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Some(user_id) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    let current = body
        .get("currentPassword")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let next = body
        .get("newPassword")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if next.chars().count() < 8 {
        return (StatusCode::BAD_REQUEST, "新密码至少 8 位").into_response();
    }
    let db = state.hub.db();
    let Some(username) = db
        .users()
        .into_iter()
        .find(|(id, _, _)| *id == user_id)
        .map(|(_, name, _)| name)
    else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    if db.verify_login(&username, current).is_none() {
        return (StatusCode::UNAUTHORIZED, "当前密码不正确").into_response();
    }
    if let Err(reason) = db.reset_password(&username, next) {
        return (StatusCode::INTERNAL_SERVER_ERROR, reason).into_response();
    }
    db.audit("user.password_change", None, None, "{}");
    // reset_password 清掉了全部会话——给当前浏览器发一张新会话，其余端需重新登录。
    let ip = client_ip(&headers, &addr, &state.trusted_proxies);
    let token = db.create_session(&user_id, &ip);
    let secure = if state.public_proto == "https" {
        "; Secure"
    } else {
        ""
    };
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            HeaderValue::from_str(&format!(
                "qx_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{secure}"
            ))
            .expect("会话 cookie"),
        )],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

/// 会话列表（设置页）：只列当前用户自己的会话；current 标记本浏览器。
async fn console_sessions(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    let Some(user_id) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    let current_hash = cookie_value(&headers, "qx_session")
        .map(|token| crate::crypto::sha256_hex(token.as_bytes()));
    let sessions: Vec<serde_json::Value> = state
        .hub
        .db()
        .user_sessions(&user_id)
        .into_iter()
        .map(|session| {
            json!({
                "tokenHash": session.token_hash,
                "createdAt": session.created_at,
                "expiresAt": session.expires_at,
                "lastSeenAt": session.last_seen_at,
                "lastIp": session.last_ip,
                "current": current_hash.as_deref() == Some(session.token_hash.as_str()),
            })
        })
        .collect();
    Json(json!({ "sessions": sessions })).into_response()
}

/// 踢会话（设置页）：按会话哈希删除，仅限本人会话（db 层守卫）。
async fn console_session_kick(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(hash): axum::extract::Path<String>,
) -> Response {
    let Some(user_id) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, "会话标识非法").into_response();
    }
    if !state.hub.db().kick_session(&user_id, &hash) {
        return (StatusCode::NOT_FOUND, "会话不存在").into_response();
    }
    state.hub.db().audit("user.session_kick", None, None, "{}");
    Json(json!({ "ok": true })).into_response()
}

/// KV 只读列表（B3 任务3 数据页）：只暴露白名单命名空间，不含值本体。
async fn console_kv_list(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let entries: Vec<serde_json::Value> = state
        .hub
        .db()
        .kv_list()
        .into_iter()
        .map(|entry| {
            json!({
                "namespace": entry.namespace,
                "key": entry.key,
                "rev": entry.rev,
                "updatedBy": entry.updated_by,
                "updatedAt": entry.updated_at,
                "size": entry.size,
            })
        })
        .collect();
    Json(json!({ "entries": entries })).into_response()
}

/// KV 只读查看：白名单外/不存在一律 404（不泄露存在性）。
async fn console_kv_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path((namespace, key)): axum::extract::Path<(String, String)>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let Some(entry) = state.hub.db().kv_get(&namespace, &key) else {
        return (StatusCode::NOT_FOUND, "条目不存在").into_response();
    };
    let value = entry.value.as_deref().map(|bytes| {
        serde_json::from_slice::<serde_json::Value>(bytes).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(bytes).into_owned())
        })
    });
    Json(json!({
        "namespace": namespace,
        "key": key,
        "rev": entry.rev,
        "deleted": entry.deleted,
        "updatedBy": entry.updated_by,
        "updatedAt": entry.updated_at,
        "value": value,
    }))
    .into_response()
}

// ---- 控制台笔记（docs/34 §3.1）：console 是第四个同步客户端，写走与 PC/手机同一套 CAS ----

/// 笔记行 → JSON（console 契约）：tags 一律数组（db::tags_array 归一）；
/// content 按 UTF-8 内联（非 UTF-8/列表行为 null）。
fn note_json(row: &crate::db::NoteRow) -> serde_json::Value {
    json!({
        "id": row.id,
        "rev": row.rev,
        "deleted": row.deleted,
        "title": row.title,
        "tags": crate::db::tags_array(&row.tags),
        "folder": row.folder,
        "pinned": row.pinned,
        "mtimeMs": row.mtime_ms,
        "size": row.size,
        "contentHash": row.content_hash,
        "content": row
            .content
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok()),
        "updatedBy": row.updated_by,
        "updatedAt": row.updated_at,
    })
}

/// console 笔记写体：与 sync NotePutBody 同语义，字段名 expectedRevision（docs/34 契约）。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ConsoleNoteBody {
    title: String,
    tags: Vec<String>,
    folder: String,
    pinned: bool,
    body: String,
    expected_revision: i64,
    mtime_ms: Option<i64>,
}

/// console 笔记审计：复用 db.audit，detail 带 via=console 与操作者。
fn console_note_audit(state: &EdgeState, event: &str, detail: serde_json::Value) {
    state.hub.db().audit(event, None, None, &detail.to_string());
}

/// 409 冲突响应：附服务端当前版本全文（重读一次），供合并 UI 左右对照。
fn note_conflict(state: &EdgeState, id: &str) -> Response {
    let current = state
        .hub
        .db()
        .note_get(id)
        .ok()
        .flatten()
        .map(|row| note_json(&row))
        .unwrap_or(serde_json::Value::Null);
    (
        StatusCode::CONFLICT,
        Json(json!({ "error": "conflict", "current": current })),
    )
        .into_response()
}

/// GET /console/api/notes —— 列表：q 搜标题+正文（LIKE），tag 精确，folder 前缀
/// 过滤（含子文件夹），includeDeleted 含墓碑；pinned 优先排序；folders 为现存
/// 文件夹全集（B4 文件夹树）。
async fn console_notes_list(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let q = params.get("q").map(String::as_str).unwrap_or("");
    let tag = params.get("tag").map(String::as_str).unwrap_or("");
    let folder = params.get("folder").map(String::as_str).unwrap_or("");
    let include_deleted = params
        .get("includeDeleted")
        .is_some_and(|v| v == "1" || v == "true");
    let db = state.hub.db();
    let result = db
        .note_list(q, tag, folder, include_deleted, 500)
        .and_then(|rows| {
            db.note_folders(include_deleted)
                .map(|folders| (rows, folders))
        });
    match result {
        Ok((rows, folders)) => {
            let notes: Vec<serde_json::Value> = rows.iter().map(note_summary_json).collect();
            Json(json!({ "notes": notes, "folders": folders })).into_response()
        }
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /console/api/notes/{id} —— 单篇含正文（content）。
async fn console_note_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    match state.hub.db().note_get(&id) {
        Ok(Some(row)) => Json(note_json(&row)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "笔记不存在" })),
        )
            .into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// POST /console/api/notes —— 新建：服务端分配 id，baseRev=0 → rev=1。
async fn console_note_create(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    Json(payload): Json<ConsoleNoteBody>,
) -> Response {
    let Some(user) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    let id = format!("note-{}", crate::crypto::random_hex(8));
    let tags = serde_json::to_string(&payload.tags).unwrap_or_else(|_| "[]".into());
    match state.hub.db().note_put(
        &id,
        0,
        &payload.title,
        &tags,
        &payload.folder,
        payload.pinned,
        payload.body.as_bytes(),
        false,
        payload.mtime_ms,
        &user,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            console_note_audit(
                &state,
                "note.create",
                json!({ "via": "console", "id": id, "rev": rev, "user": user }),
            );
            Json(json!({ "id": id, "rev": rev, "updatedAt": updated_at })).into_response()
        }
        // 随机 id 撞库（概率可忽略）：按冲突处理，客户端重试即可。
        Ok(crate::db::SyncWrite::Conflict { .. }) => note_conflict(&state, &id),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// PUT /console/api/notes/{id} —— CAS 更新（expectedRevision）。
/// 409 附服务端当前版本全文，供合并 UI。
async fn console_note_put(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(payload): Json<ConsoleNoteBody>,
) -> Response {
    let Some(user) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    match state.hub.db().note_get(&id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response();
        }
        Err(cause) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response();
        }
    }
    let tags = serde_json::to_string(&payload.tags).unwrap_or_else(|_| "[]".into());
    match state.hub.db().note_put(
        &id,
        payload.expected_revision,
        &payload.title,
        &tags,
        &payload.folder,
        payload.pinned,
        payload.body.as_bytes(),
        false,
        payload.mtime_ms,
        &user,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            console_note_audit(
                &state,
                "note.update",
                json!({ "via": "console", "id": id, "rev": rev, "user": user }),
            );
            Json(json!({ "rev": rev, "updatedAt": updated_at })).into_response()
        }
        Ok(crate::db::SyncWrite::Conflict { .. }) => note_conflict(&state, &id),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// DELETE /console/api/notes/{id} —— 默认软删（墓碑），复用 note_put deleted=true；
/// 已删幂等。?hard=1 真删（B4 契约4）：notes 行+快照+孤儿 blob，change_log 出
/// purged 墓碑传播到所有同步端。
async fn console_note_delete(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let Some(user) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    let hard = query
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .any(|(k, v)| k == "hard" && (v == "1" || v == "true"));
    if hard {
        return match state.hub.db().note_hard_delete(&id, &user) {
            Ok(true) => {
                console_note_audit(
                    &state,
                    "note.hard_delete",
                    json!({ "via": "console", "id": id, "user": user }),
                );
                Json(json!({ "ok": true })).into_response()
            }
            Ok(false) => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response(),
            Err(cause) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response(),
        };
    }
    let row = match state.hub.db().note_get(&id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response();
        }
        Err(cause) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response();
        }
    };
    if row.deleted {
        return Json(json!({ "ok": true, "rev": row.rev, "updatedAt": row.updated_at }))
            .into_response();
    }
    match state.hub.db().note_put(
        &id,
        row.rev,
        &row.title,
        &row.tags,
        &row.folder,
        row.pinned,
        b"",
        true,
        Some(row.mtime_ms),
        &user,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            console_note_audit(
                &state,
                "note.delete",
                json!({ "via": "console", "id": id, "rev": rev, "user": user }),
            );
            Json(json!({ "ok": true, "rev": rev, "updatedAt": updated_at })).into_response()
        }
        Ok(crate::db::SyncWrite::Conflict { .. }) => note_conflict(&state, &id),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// POST /console/api/notes/{id}/restore —— 回收站恢复：墓碑行内正文带回，rev+1；未删幂等。
async fn console_note_restore(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let Some(user) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    let row = match state.hub.db().note_get(&id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response();
        }
        Err(cause) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response();
        }
    };
    if !row.deleted {
        return Json(json!({ "ok": true, "rev": row.rev, "updatedAt": row.updated_at }))
            .into_response();
    }
    let body = row.content.clone().unwrap_or_default();
    match state.hub.db().note_put(
        &id,
        row.rev,
        &row.title,
        &row.tags,
        &row.folder,
        row.pinned,
        &body,
        false,
        Some(row.mtime_ms),
        &user,
    ) {
        Ok(crate::db::SyncWrite::Applied { rev, updated_at }) => {
            console_note_audit(
                &state,
                "note.restore",
                json!({ "via": "console", "id": id, "rev": rev, "user": user }),
            );
            Json(json!({ "ok": true, "rev": rev, "updatedAt": updated_at })).into_response()
        }
        Ok(crate::db::SyncWrite::Conflict { .. }) => note_conflict(&state, &id),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /console/api/notes/{id}/versions —— 快照列表（rev 降序，不带正文）。
async fn console_note_versions(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let db = state.hub.db();
    match db.note_get(&id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "笔记不存在" })),
            )
                .into_response()
        }
        Err(cause) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": cause })),
            )
                .into_response()
        }
    }
    match db.note_versions(&id) {
        Ok(versions) => {
            let items: Vec<serde_json::Value> =
                versions.iter().map(|v| version_json(v, false)).collect();
            Json(json!({ "versions": items })).into_response()
        }
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /console/api/notes/{id}/versions/{rev} —— 单版全文（版本对照）。
async fn console_note_version_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path((id, rev)): axum::extract::Path<(String, String)>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let Ok(rev) = rev.parse::<i64>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "rev 必须是整数" })),
        )
            .into_response();
    };
    match state.hub.db().note_version_get(&id, rev) {
        Ok(Some(ver)) => Json(version_json(&ver, true)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "版本不存在" })),
        )
            .into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// console 版本恢复体：expectedRevision 可省略（省略 = 不做客户端 CAS 预检）。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ConsoleRestoreBody {
    expected_revision: Option<i64>,
}

/// POST /console/api/notes/{id}/versions/{rev}/restore —— 目标版内容作为新一次
/// put（rev+1）；409 附服务端全文（走既有合并 UI）。body {expectedRevision} 可省略（空体容忍）。
async fn console_note_version_restore(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path((id, rev)): axum::extract::Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(user) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    let Ok(rev) = rev.parse::<i64>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "rev 必须是整数" })),
        )
            .into_response();
    };
    let base_rev = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<ConsoleRestoreBody>(&body) {
            Ok(parsed) => parsed.expected_revision,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "请求体不是合法 JSON" })),
                )
                    .into_response();
            }
        }
    };
    match note_restore_version(&state, &id, rev, base_rev, &user) {
        Ok((new_rev, updated_at)) => {
            console_note_audit(
                &state,
                "note.version_restore",
                json!({ "via": "console", "id": id, "fromRev": rev, "rev": new_rev, "user": user }),
            );
            Json(json!({ "ok": true, "rev": new_rev, "updatedAt": updated_at })).into_response()
        }
        Err(RestoreFail::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "笔记不存在" })),
        )
            .into_response(),
        Err(RestoreFail::VersionNotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "版本不存在" })),
        )
            .into_response(),
        Err(RestoreFail::Conflict { .. }) => note_conflict(&state, &id),
        Err(RestoreFail::Db(cause)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// 图片魔数嗅探：只认 png/jpeg/gif/webp（拒 SVG——内嵌脚本可 XSS）。
fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// POST /console/api/blobs —— 图片上传（raw bytes）：魔数校验 → sha256 去重入库。
async fn console_blob_put(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(user) = session_auth(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    };
    if body.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "空文件" }))).into_response();
    }
    let Some(mime) = image_mime(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "仅支持 png/jpeg/gif/webp 图片" })),
        )
            .into_response();
    };
    let sha = crate::crypto::sha256_hex(&body);
    match state.hub.db().blob_put(&sha, &body) {
        Ok(()) => {
            console_note_audit(
                &state,
                "note.blob",
                json!({ "via": "console", "sha256": sha, "size": body.len(), "user": user }),
            );
            Json(json!({
                "sha256": sha,
                "size": body.len(),
                "mime": mime,
                "url": format!("/console/api/blobs/{sha}"),
            }))
            .into_response()
        }
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// GET /console/api/blobs/{sha256} —— 会话鉴权的图片读取（<img> 渲染用；
/// /api/sync/blobs 要设备凭据，console 用不了）。内容寻址 → 长缓存。
async fn console_blob_get(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    axum::extract::Path(sha): axum::extract::Path<String>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    if !sha256_path(&sha) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "sha256 必须是 64 位十六进制" })),
        )
            .into_response();
    }
    match state.hub.db().blob_get(&sha) {
        Ok(Some(content)) => {
            let mime = image_mime(&content).unwrap_or("application/octet-stream");
            (
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                content,
            )
                .into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "无此 blob" }))).into_response(),
        Err(cause) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": cause })),
        )
            .into_response(),
    }
}

/// 概览一页（docs/20 §4.3）：KPI、水位、实例表、24h 流量形状。
async fn console_overview(State(state): State<Arc<EdgeState>>, headers: HeaderMap) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let db = state.hub.db();
    let now = crate::db::unix_now();
    let since_bucket = traffic_window_start(now);
    let fleet = state.hub.fleet();
    let levels = state.hub.governance().snapshot_levels();
    let buckets = db.traffic_buckets(since_bucket);
    let (throttled, interactive_throttled) = db.throttle_24h(since_bucket);

    let mut interactive = vec![0i64; 24];
    let mut other = vec![0i64; 24];
    for (bucket, interactive_bytes, other_bytes) in buckets {
        let offset = ((bucket - since_bucket) / 3600) as usize;
        if offset < 24 {
            interactive[offset] = interactive_bytes;
            other[offset] = other_bytes;
        }
    }
    let bytes24h: i64 = interactive.iter().sum::<i64>() + other.iter().sum::<i64>();
    let live = state.hub.governance().live_sessions();
    let rows = db.instances();
    let day_ago = now - 86400;
    let mut alerts: Vec<serde_json::Value> = Vec::new();
    let mut offline_for_max: Option<i64> = None;
    let instances: Vec<serde_json::Value> = fleet
        .iter()
        .map(|item| {
            let level = levels.iter().find(|level| level.instance == item.id);
            let row = rows.iter().find(|row| row.id == item.id);
            // 设备关联来自在途会话：这台实例此刻正被哪些设备用着。
            let mut ids: Vec<String> = live
                .iter()
                .filter(|session| session.instance == item.id)
                .filter_map(|session| session.device.clone())
                .collect();
            ids.sort();
            ids.dedup();
            // 告警位（B3 任务3）：离线时长 / 令牌到期 / 24h 重连次数，全部来自现有事实。
            let offline_for = if !item.online {
                row.filter(|row| row.last_seen_at > 0)
                    .map(|row| (now - row.last_seen_at).max(0))
            } else {
                None
            };
            if let Some(seconds) = offline_for {
                offline_for_max =
                    Some(offline_for_max.map_or(seconds, |max: i64| max.max(seconds)));
                alerts.push(json!({
                    "kind": "instance-offline",
                    "instanceId": item.id,
                    "name": item.name,
                    "seconds": seconds,
                }));
            }
            let expires_at = row.and_then(|row| row.expires_at);
            if let Some(at) = expires_at {
                if at <= now {
                    alerts.push(json!({
                        "kind": "token-expired",
                        "instanceId": item.id,
                        "name": item.name,
                        "expiresAt": at,
                    }));
                } else if at - now <= 7 * 86400 {
                    alerts.push(json!({
                        "kind": "token-expiring",
                        "instanceId": item.id,
                        "name": item.name,
                        "expiresAt": at,
                        "daysLeft": (at - now) / 86400,
                    }));
                }
            }
            let reconnects = db.audit_event_count("instance.online", Some(&item.id), day_ago);
            if reconnects > 3 {
                alerts.push(json!({
                    "kind": "reconnects",
                    "instanceId": item.id,
                    "name": item.name,
                    "count": reconnects,
                }));
            }
            json!({
                "id": item.id,
                "name": item.name,
                "online": item.online,
                "version": item.qianxun,
                "connectedFor": serde_json::Value::Null,
                "devices": ids,
                "bytes1h": db.instance_bytes_1h(&item.id, hour_bucket(now)),
                "expiresAt": expires_at,
                "reconnects24h": reconnects,
                "offlineFor": offline_for,
                "status": match (item.online, level) {
                    (false, _) => "offline",
                    // 有在途 bulk 或带宽桶快见底 = 「受限」（docs/20 §4.3）。
                    (true, Some(level)) if level.bulk > 0 || level.bw < 0.2 => "limited",
                    _ => "ok",
                },
            })
        })
        .collect();
    // 证书到期：TLS 在反代终结，服务端无证书事实——留 env 钩子给运维注入到期时间戳。
    if let Ok(raw) = std::env::var("QX_CERT_EXPIRES_AT") {
        if let Ok(at) = raw.trim().parse::<i64>() {
            if at - now <= 14 * 86400 {
                alerts.push(json!({
                    "kind": "cert-expiring",
                    "expiresAt": at,
                    "daysLeft": ((at - now) / 86400).max(0),
                }));
            }
        }
    }

    let caps = state.hub.governance().caps();
    let waterline = json!({
        "interactive": {
            "level": levels.iter().map(|level| level.interactive).sum::<usize>(),
            "cap": caps.interactive,
        },
        "page": {
            "level": levels.iter().map(|level| level.page).sum::<usize>(),
            "cap": caps.page,
        },
        "bulk": {
            "level": levels.iter().map(|level| level.bulk).sum::<usize>(),
            "cap": caps.bulk,
        },
        "bandwidth": {
            // 带宽用「已用百分比」而不是字节：M2 没有时间序列的字节语义，
            // 但桶的余量是实时事实（docs/20 §4.3）。
            "level": (levels
                .iter()
                .map(|level| 1.0 - level.bw)
                .fold(0.0f64, f64::max) * 100.0)
                .round() as i64,
            "cap": 100,
        },
    });

    Json(json!({
        "server": { "version": crate::version(), "commit": commit_sha() },
        "kpi": {
            "instancesOnline": fleet.iter().filter(|item| item.online).count(),
            "instancesTotal": fleet.len(),
            "instancesOfflineFor": offline_for_max,
            "activeDevices": db.devices().iter().filter(|device| !device.revoked).count(),
            "bytes24h": bytes24h,
            "throttled24h": throttled,
            "interactiveThrottled24h": interactive_throttled,
        },
        "waterline": waterline,
        "instances": instances,
        "alerts": alerts,
        "traffic": { "interactive": interactive, "other": other },
        "generatedAt": now,
    }))
    .into_response()
}

/// 审计页：游标翻页（比 OFFSET 稳——翻页期间有新事件也不会错位）。
async fn console_audit(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    const PAGE: usize = 60;
    let rows = state.hub.db().audit_query(
        params.get("type").map(String::as_str),
        params.get("instance").map(String::as_str),
        params
            .get("from")
            .and_then(|value| value.parse::<i64>().ok()),
        params
            .get("until")
            .and_then(|value| value.parse::<i64>().ok()),
        params
            .get("cursor")
            .and_then(|value| value.parse::<i64>().ok()),
        PAGE + 1,
    );
    let next_cursor = if rows.len() > PAGE {
        rows.get(PAGE - 1)
            .map(|row| row.id)
            .map(|id| id.to_string())
    } else {
        None
    };
    let events: Vec<serde_json::Value> = rows
        .iter()
        .take(PAGE)
        .map(|row| {
            json!({
                "id": row.id,
                "at": row.at,
                "event": row.event,
                "instanceId": row.instance_id,
                "deviceId": row.device_id,
                "detail": serde_json::from_str::<serde_json::Value>(&row.detail_json)
                    .unwrap_or(serde_json::Value::Null),
            })
        })
        .collect();
    Json(json!({ "events": events, "nextCursor": next_cursor })).into_response()
}

/// CSV 导出：一次最多 5000 行（够审一次，又不至于把浏览器撑死）。
async fn console_audit_csv(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if session_auth(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, "未登录").into_response();
    }
    let rows = state.hub.db().audit_query(
        params.get("type").map(String::as_str),
        params.get("instance").map(String::as_str),
        params
            .get("from")
            .and_then(|value| value.parse::<i64>().ok()),
        params
            .get("until")
            .and_then(|value| value.parse::<i64>().ok()),
        None,
        5000,
    );
    let mut out = String::from("time,event,instance,device,detail\n");
    for row in rows.iter().rev() {
        out.push_str(&format!(
            "{},{},{},{},{}\n",
            csv_field(&format_iso(row.at)),
            csv_field(&row.event),
            csv_field(row.instance_id.as_deref().unwrap_or("")),
            csv_field(row.device_id.as_deref().unwrap_or("")),
            csv_field(&row.detail_json)
        ));
    }
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"audit.csv\""),
            ),
        ],
        out,
    )
        .into_response()
}

/// CSV 字段转义：引号/逗号/换行任一出现就整体加引号（Excel 会拒绝别的写法）。
fn csv_field(value: &str) -> String {
    if value.contains(['"', ',', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn format_iso(at: i64) -> String {
    // 审计导出要能直接进 Excel：不引 chrono，用 civil_from_days 手算 UTC。
    let days = at.div_euclid(86400);
    let secs = at.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// 天 → 民用日期（Howard Hinnant 的算法）。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---- 实例入口：设 cookie 后回根（docs/19 §3.1）----

/// 种下 `qx_iid` cookie 并把浏览器送回 `target`。
fn instance_entry_into(iid: &str, target: &str) -> Response {
    let cookie = format!("qx_iid={iid}; Path=/; HttpOnly; Max-Age=31536000; SameSite=Lax");
    (
        StatusCode::FOUND,
        [
            (
                header::LOCATION,
                HeaderValue::from_str(target).expect("目标来自已校验的路径段"),
            ),
            (
                header::SET_COOKIE,
                HeaderValue::from_str(&cookie).expect("iid 来自路径段"),
            ),
        ],
    )
        .into_response()
}

/// `/i/{iid}` 与 `/i/{iid}/`：单路径参数，回根（query 原样带过去）。
///
/// query 也要留着：桌面端 DSH Web 的地址形如 `/?token=…`，丢了等于
/// 把链接分享出去后对方必然登不上。
async fn instance_entry(
    axum::extract::Path(iid): axum::extract::Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    let target = match query {
        Some(query) => format!("/?{query}"),
        None => String::from("/"),
    };
    instance_entry_into(&iid, &target)
}

/// `/i/{iid}/{*rest}`：两个路径参数。
///
/// 这条早先和 `instance_entry` 共用一个处理器，而那个处理器只声明了
/// `Path<String>`（一个参数）。axum 在**运行期**拒绝抽取：
/// `Wrong number of path arguments for 'Path'. Expected 1 but got 2`
/// ——深链接下的静态资源（`/i/{iid}/assets/*.js`）统统 500，页面拿不到
/// JS/CSS；而首页不带 rest 段、走的另一条路由，所以「手机上打开没问题、
/// 收藏的深链接全挂」这种组合能长期存活而不被发现。
///
/// 反过来也不能让单参数路由来用这个双参数签名（会变成 Expected 2 but got 1），
/// 所以拆成两个处理器，共用 `instance_entry_into`。
async fn instance_deep_entry(
    axum::extract::Path((iid, rest)): axum::extract::Path<(String, String)>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    // 通配段不含前导斜杠。`/i/{iid}/设置` 要落到 `/设置` 而不是被踢回首页，
    // 否则收藏的深链接等于失效；query 也要带过去（DSH Web 用 ?token= 鉴权）。
    let mut target = format!("/{rest}");
    if let Some(query) = query {
        target.push('?');
        target.push_str(&query);
    }
    instance_entry_into(&iid, &target)
}

// ---- 会话代理（数据面）----

/// 配额句柄的共享壳：body 流结束或被放弃（客户端断开）都经 Drop 归还配额。
struct GuardSlot(Mutex<Option<Guard>>);

impl Drop for GuardSlot {
    fn drop(&mut self) {
        self.0.lock().expect("guard 锁").take();
    }
}

impl GuardSlot {
    fn add_bytes(&self, chunk: u64) -> Option<Duration> {
        self.0
            .lock()
            .expect("guard 锁")
            .as_mut()
            .and_then(|guard| guard.add_bytes(chunk))
    }

    fn promote_if_sse(&self, content_type: Option<&HeaderValue>) {
        let is_sse = content_type
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        if is_sse {
            if let Some(guard) = self.0.lock().expect("guard 锁").as_mut() {
                guard.promote_interactive();
            }
        }
    }
}

async fn proxy(
    State(state): State<Arc<EdgeState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request<axum::body::Body>,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let query = parts.uri.query().unwrap_or("");
    let path = parts.uri.path().to_owned();
    // /api/sync、/api/notes、/api/kv 是服务端本地的同步数据面（notes/kv/blob），
    // 未匹配的路径说明客户端请求了不存在的资源——绝不能 fallback 代理到在线
    // PC（会得到 PC 端的假 200 且不落库，BUG-2），直接 404。合法形态是注册路由
    // （/api/sync/{changes,blobs}、/api/notes[/{id}[/versions[/{rev}[/restore]]]]、
    // /api/kv/{ns}/{key}），不受影响。
    if path.starts_with("/api/sync/")
        || path == "/api/notes"
        || path.starts_with("/api/notes/")
        || path.starts_with("/api/kv/")
    {
        return (StatusCode::NOT_FOUND, "未知同步路径").into_response();
    }
    // hyper 服务端把升级句柄预置在「请求 extensions」里（axum WS 同源）；先取走。
    let on_edge_upgrade = parts.extensions.remove::<hyper::upgrade::OnUpgrade>();

    // 路由键：设备（服务器级）+ 目标实例（cookie）。
    let Some(device) = device_auth(&state, &parts.headers, query) else {
        if path == "/" {
            // 域名门面：未认证访客一律先到登录页（管理面）；
            // 手机配对入口在登录页页脚，避免把配对页当门面。
            return Redirect::to("/login").into_response();
        }
        return (StatusCode::UNAUTHORIZED, "未配对设备").into_response();
    };
    state.hub.db().touch_device(&device.id);
    // 来源 IP 只在变化时写库（反代热路径，见 db::touch_device_from 的注释）。
    state.hub.db().touch_device_from(
        &device.id,
        &client_ip(&parts.headers, &peer, &state.trusted_proxies),
    );
    let Some(iid) = cookie_value(&parts.headers, "qx_iid") else {
        return Redirect::to("/qx-fleet").into_response();
    };

    // 治理：分类 + 准入（docs/19 §5）。
    let is_upgrade = parts
        .headers
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let body_len = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let class = Class::of_request(is_upgrade, body_len);
    // 归因到设备：设备页的 24h 流量 / 占配额 / 当前会话都从这里来（docs/20 §4.2）。
    let guard = match state
        .hub
        .governance()
        .admit(&iid, Some(device.id.as_str()), class)
        .await
    {
        Ok(guard) => guard,
        Err(Reject::Busy { retry_after_secs }) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [
                    (
                        header::RETRY_AFTER,
                        HeaderValue::from_str(&retry_after_secs.to_string()).expect("数字"),
                    ),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
            )
                .into_response();
        }
        Err(Reject::Shed) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, HeaderValue::from_static("2"))],
            )
                .into_response();
        }
    };
    let slot = Arc::new(GuardSlot(Mutex::new(Some(guard))));

    // 请求体：有界缓冲（≤16MiB）并记账。
    let body_bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(cause) => {
            return (StatusCode::BAD_REQUEST, format!("读取请求体失败：{cause}")).into_response()
        }
    };
    if body_bytes.len() > MAX_BODY {
        return (StatusCode::PAYLOAD_TOO_LARGE, "请求体超限").into_response();
    }
    slot.add_bytes(body_bytes.len() as u64);

    // 开流（在线性由 hub 判定）。
    let stream = match state.hub.open_stream(&iid).await {
        Ok(stream) => stream,
        Err(_) => {
            return (
                StatusCode::BAD_GATEWAY,
                [(header::RETRY_AFTER, HeaderValue::from_static("2"))],
            )
                .into_response();
        }
    };

    // 组装转发请求：Host 重写 + 逐跳剥离 + 边缘盖章（docs/19 §4.3）。
    let mut builder = Request::builder()
        .method(parts.method.clone())
        .uri(
            axum::http::Uri::builder()
                .path_and_query(
                    parts
                        .uri
                        .path_and_query()
                        .map(|value| value.as_str().to_owned())
                        .unwrap_or_else(|| path.clone()),
                )
                .build()
                .expect("uri 重建"),
        )
        .version(axum::http::Version::HTTP_11);
    {
        let headers = builder.headers_mut().expect("builder 有效");
        for (name, value) in parts.headers.iter() {
            if STRIP_HEADERS.contains(&name.as_str()) {
                continue;
            }
            headers.insert(name, value.clone());
        }
        headers.insert(
            HeaderName::from_static("host"),
            HeaderValue::from_str(&state.public_host).expect("配置合法"),
        );
        headers.insert(
            HeaderName::from_static("x-qx-device"),
            HeaderValue::from_str(&device.id).expect("id hex"),
        );
        if let Some(secret) = state.hub.edge_secret(&iid) {
            if let Ok(value) = HeaderValue::from_str(&secret) {
                headers.insert(HeaderName::from_static("x-qx-edge"), value);
            }
        }
        headers.insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_str(&peer.ip().to_string())
                .unwrap_or(HeaderValue::from_static("unknown")),
        );
        headers.insert(
            HeaderName::from_static("x-forwarded-proto"),
            HeaderValue::from_static(state.public_proto),
        );
        // 升级请求必须带 Connection: Upgrade 才有升级语义（剥离逐跳头后按需补回）。
        if is_upgrade {
            headers.insert(
                HeaderName::from_static("connection"),
                HeaderValue::from_static("Upgrade"),
            );
        }
    }
    let forwarded = builder
        .body(axum::body::Body::from(body_bytes))
        .expect("头已校验");

    // 一流一事务（docs/19 §4.2）。
    let mut response = match tunnel::round_trip(stream, forwarded).await {
        Ok(response) => response,
        Err(cause) => {
            return (StatusCode::BAD_GATEWAY, format!("实例不可达：{cause}")).into_response()
        }
    };

    // 响应头处理：SSE 升格 interactive；101 走透传桥。
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let Some(on_edge) = on_edge_upgrade else {
            return (StatusCode::BAD_GATEWAY, "升级句柄缺失").into_response();
        };
        let trace = std::env::var("QX_WS_TRACE").is_ok();
        let trace_id = format!(
            "iid={iid} dev={} peer={peer} path={path}",
            &device.id[..device.id.len().min(12)]
        );
        if trace {
            eprintln!("[ws-trace] open {trace_id}");
        }
        return upgrade_passthrough(&mut response, on_edge, slot, trace_id, trace).await;
    }
    slot.promote_if_sse(response.headers().get(header::CONTENT_TYPE));

    let (response_parts, response_body) = response.into_parts();
    let data_stream = response_body.into_data_stream();
    let body_slot = slot.clone();
    let shaped =
        futures_util::stream::unfold((data_stream, Some(body_slot)), |mut state| async move {
            let slot = match state.1.take() {
                Some(slot) => slot,
                None => return None,
            };
            match state.0.next().await {
                Some(Ok(chunk)) => {
                    if let Some(delay) = slot.add_bytes(chunk.len() as u64) {
                        tokio::time::sleep(delay).await;
                    }
                    Some((
                        Ok::<axum::body::Bytes, std::io::Error>(chunk),
                        (state.0, Some(slot)),
                    ))
                }
                Some(Err(_)) | None => None,
            }
        });
    let mut builder = Response::builder().status(response_parts.status);
    *builder.headers_mut().expect("builder 有效") = response_parts.headers;
    builder
        .body(axum::body::Body::from_stream(shaped))
        .expect("头已校验")
}

/// 101 透传：边缘与隧道两侧各自升级后桥接原始字节（WS 帧端到端原样通过）。
///
/// 边缘侧句柄来自「请求 extensions」（hyper 服务端语义）；隧道侧来自
/// hyper 客户端的 101 响应（response extensions）。
async fn upgrade_passthrough(
    tunnel_response: &mut hyper::Response<hyper::body::Incoming>,
    on_edge: hyper::upgrade::OnUpgrade,
    slot: Arc<GuardSlot>,
    trace_id: String,
    trace: bool,
) -> Response {
    let on_tunnel = hyper::upgrade::on(&mut *tunnel_response);

    let mut edge_response = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .body(axum::body::Body::empty())
        .expect("builder 有效");
    {
        let headers = edge_response.headers_mut();
        for (name, value) in tunnel_response.headers().iter() {
            headers.insert(name, value.clone());
        }
    }

    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let (edge, tunneled) = tokio::join!(on_edge, on_tunnel);
        let (edge_ok, tunneled_ok) = (edge.is_ok(), tunneled.is_ok());
        // TokioIo 双向桥：Upgraded(hyper rt) → tokio io（hyper-util rt::tokio 的反向 impl）。
        if let (Ok(edge), Ok(tunneled)) = (edge, tunneled) {
            if trace {
                eprintln!("[ws-trace] bridged {trace_id} t=+{:?}", started.elapsed());
            }
            let mut edge = hyper_util::rt::TokioIo::new(edge);
            let mut tunneled = hyper_util::rt::TokioIo::new(tunneled);
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut edge_buf = [0u8; 16 * 1024];
            let mut tunnel_buf = [0u8; 16 * 1024];
            let (mut up_bytes, mut down_bytes) = (0u64, 0u64);
            loop {
                tokio::select! {
                    readable = edge.read(&mut edge_buf) => {
                        match readable {
                            Ok(0) | Err(_) => {
                                if trace {
                                    eprintln!("[ws-trace] edge->tunnel closed {trace_id} up={up_bytes}B down={down_bytes}B t=+{:?}", started.elapsed());
                                }
                                break;
                            }
                            Ok(n) => {
                                up_bytes += n as u64;
                                if trace {
                                    eprintln!("[ws-trace] up(edge->tunnel) {trace_id} n={n} first={:02x?} t=+{:?}", &edge_buf[..n.min(64)], started.elapsed());
                                }
                                if let Some(delay) = slot.add_bytes(n as u64) {
                                    tokio::time::sleep(delay).await;
                                }
                                if tunneled.write_all(&edge_buf[..n]).await.is_err() {
                                    if trace {
                                        eprintln!("[ws-trace] tunnel WRITE FAILED {trace_id} n={n} up={up_bytes}B t=+{:?}", started.elapsed());
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    readable = tunneled.read(&mut tunnel_buf) => {
                        match readable {
                            Ok(0) | Err(_) => {
                                if trace {
                                    eprintln!("[ws-trace] tunnel->edge closed {trace_id} up={up_bytes}B down={down_bytes}B t=+{:?}", started.elapsed());
                                }
                                break;
                            }
                            Ok(n) => {
                                down_bytes += n as u64;
                                if trace {
                                    eprintln!("[ws-trace] down(tunnel->edge) {trace_id} n={n} first={:02x?} t=+{:?}", &tunnel_buf[..n.min(64)], started.elapsed());
                                }
                                if let Some(delay) = slot.add_bytes(n as u64) {
                                    tokio::time::sleep(delay).await;
                                }
                                if edge.write_all(&tunnel_buf[..n]).await.is_err() {
                                    if trace {
                                        eprintln!("[ws-trace] edge WRITE FAILED {trace_id} n={n} down={down_bytes}B t=+{:?}", started.elapsed());
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if trace {
                eprintln!(
                    "[ws-trace] closed {trace_id} up={up_bytes}B down={down_bytes}B t=+{:?}",
                    started.elapsed()
                );
            }
            let _ = edge.shutdown().await;
            let _ = tunneled.shutdown().await;
        } else {
            if trace {
                eprintln!(
                    "[ws-trace] upgrade FAILED edge={edge_ok} tunnel={tunneled_ok} {trace_id}"
                );
            }
        }
    });

    edge_response
}

// ---- 小工具 ----

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    for value in headers.get_all(header::COOKIE) {
        let value = value.to_str().ok()?;
        for part in value.split(';') {
            let part = part.trim();
            if let Some(token) = part.strip_prefix(&prefix) {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then_some(value)
    })
}

// ---- 静态页（inline，无构建链）----

fn pair_html(code: &str) -> String {
    format!(
        r#"<!doctype html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>配对 · 千寻</title><style>
body{{font-family:system-ui;margin:0;background:#0f1115;color:#e6e8ee;display:flex;min-height:100vh;align-items:center;justify-content:center}}
.card{{background:#171a21;border:1px solid #262b36;border-radius:14px;padding:28px;width:min(92vw,360px)}}
h1{{font-size:18px;margin:0 0 6px}} p{{color:#8b93a7;font-size:13px;margin:6px 0 18px}}
input{{width:100%;box-sizing:border-box;padding:12px;border-radius:10px;border:1px solid #2c3240;background:#0f1115;color:#e6e8ee;font-size:16px;margin-bottom:10px}}
button{{width:100%;padding:12px;border:0;border-radius:10px;background:#2563eb;color:#fff;font-size:16px}}
.err{{color:#f87171;font-size:13px;min-height:18px}}
</style></head><body><div class="card">
<h1>配对到千寻服务端</h1><p>输入千寻远程页展示的一次性配对码</p>
<input id="code" placeholder="配对码" value="{code}" autocomplete="off">
<input id="name" placeholder="设备名（如：我的手机）" autocomplete="off">
<div class="err" id="err"></div>
<button onclick="go()">配对</button>
<script>
async function go(){{try{{
const code=document.getElementById('code').value.trim();
const name=document.getElementById('name').value.trim();
const r=await fetch('/api/pair/submit',{{method:'POST',headers:{{'content-type':'application/json'}},body:JSON.stringify({{code,name}})}});
const data=await r.json();
if(!r.ok){{document.getElementById('err').textContent=data.error||'配对失败';return;}}
localStorage.setItem('qx_token',data.token);
localStorage.setItem('qx_device',data.deviceId);
try{{await fetch('/api/enter',{{method:'POST',headers:{{'content-type':'application/json'}},body:JSON.stringify({{token:data.token}})}});}}catch(e){{}}
 location.href='/qx-fleet';
}}catch(e){{document.getElementById('err').textContent='网络错误';}}}}
</script></div></body></html>"#
    )
}

const FLEET_HTML: &str = r#"<!doctype html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>我的主机 · 千寻</title><style>
body{font-family:system-ui;margin:0;background:#0f1115;color:#e6e8ee}
.wrap{max-width:480px;margin:0 auto;padding:24px 16px}
h1{font-size:18px} .hint{color:#8b93a7;font-size:13px}
.item{display:flex;justify-content:space-between;align-items:center;background:#171a21;border:1px solid #262b36;border-radius:12px;padding:14px 16px;margin:10px 0;text-decoration:none;color:inherit}
.item.off{opacity:.45;pointer-events:none}
.dot{width:10px;height:10px;border-radius:50%;margin-right:10px;background:#3fb950;flex:none}
.dot.off{background:#6e7681}
.name{flex:1} .meta{color:#8b93a7;font-size:12px}
</style></head><body><div class="wrap">
<h1>我的主机</h1><p class="hint">点击在线主机进入会话；离线主机需先开机连网</p>
<div id="list"><p class="hint">加载中…</p></div>
<p class="hint"><a href="/qx-pair" style="color:#2563eb">重新配对</a></p>
</div><script>
let expired=false;
async function load(){
 if(expired)return;
 const token=localStorage.getItem('qx_token')||new URLSearchParams(location.search).get('token');
 if(!token){location.href='/qx-pair';return;}
 try{await fetch('/api/enter',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({token:token})});}catch(e){}
 const r=await fetch('/api/fleet?token='+encodeURIComponent(token));
 if(r.status===401){expired=true;document.getElementById('list').innerHTML='<p class="hint">凭据已过期，跳转重新配对…</p>';setTimeout(function(){location.href='/qx-pair';},1200);return;}
 const data=await r.json();
 const list=document.getElementById('list');
 list.innerHTML='';
 for(const it of data.instances){
   const a=document.createElement('a');
   a.className='item'+(it.online?'':' off');
   a.href='/i/'+it.id+'/';
   a.innerHTML='<span class="dot'+(it.online?'':' off')+'"></span><span class="name">'+it.name+
     '<div class="meta">'+(it.qianxun||'')+(it.dsh?' · DSH '+it.dsh:'')+'</div></span>'+(it.online?'<span>进入 →</span>':'<span class="meta">离线</span>');
   list.appendChild(a);
 }
 if(!data.instances.length)list.innerHTML='<p class="hint">暂无主机实例（先在服务端预置实例，再让千寻连接）</p>';
}
load();setInterval(function(){if(!document.hidden)load();},10000);
document.addEventListener('visibilitychange',function(){if(!document.hidden)load();});
</script></body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn note_change(tags: &str) -> crate::db::SyncChange {
        crate::db::SyncChange {
            cursor: 1,
            kind: "note".into(),
            namespace: String::new(),
            key: "n-1".into(),
            rev: 2,
            deleted: false,
            updated_at: 100,
            title: "标题".into(),
            tags: tags.into(),
            folder: "工作/项目".into(),
            pinned: true,
            mtime_ms: 100_000,
            size: 2,
            content_hash: "hash".into(),
            content: Some(b"v2".to_vec()),
            purged: false,
        }
    }

    #[test]
    fn 增量下发tags归一为数组() {
        // 权威形态：JSON 文本 → JSON 数组（不再是双重编码字符串）。
        let value = change_json(&note_change(r#"["甲","乙"]"#));
        assert_eq!(value["tags"], json!(["甲", "乙"]));
        // 旧字符串存储兼容：双重编码也归一为数组。
        let value = change_json(&note_change(r#""[\"a\"]""#));
        assert_eq!(value["tags"], json!(["a"]));
        // 垃圾存储 → 空数组，不 panic。
        let value = change_json(&note_change("not-json"));
        assert_eq!(value["tags"], json!([]));
        // 其余字段不受影响。
        assert_eq!(value["id"], "n-1");
        assert_eq!(value["content"], "v2");
    }

    #[test]
    fn 增量下发folder与pinned与purged() {
        // B4 契约1/Lead 定案：folder:string、pinned:bool、purged:bool 恒下发。
        let value = change_json(&note_change("[]"));
        assert_eq!(value["folder"], "工作/项目");
        assert_eq!(value["pinned"], true);
        assert_eq!(value["purged"], false);
        // 硬删合成墓碑：purged=true 且无正文。
        let mut purged = note_change("[]");
        purged.deleted = true;
        purged.purged = true;
        purged.title = String::new();
        purged.folder = String::new();
        purged.pinned = false;
        purged.content = None;
        let value = change_json(&purged);
        assert_eq!(value["purged"], true);
        assert_eq!(value["deleted"], true);
        assert_eq!(value["folder"], "");
        assert_eq!(value["pinned"], false);
        assert_eq!(value["content"], serde_json::Value::Null);
    }

    #[test]
    fn 笔记行json契约() {
        let row = crate::db::NoteRow {
            id: "n-1".into(),
            rev: 3,
            deleted: false,
            title: "标题".into(),
            tags: r#"["工作"]"#.into(),
            folder: "工作/项目".into(),
            pinned: true,
            mtime_ms: 100_000,
            size: 2,
            content_hash: "hash".into(),
            content: Some(b"v2".to_vec()),
            updated_by: "user-1".into(),
            updated_at: 100,
        };
        let value = note_json(&row);
        assert_eq!(value["tags"], json!(["工作"]));
        assert_eq!(value["folder"], "工作/项目");
        assert_eq!(value["pinned"], true);
        assert_eq!(value["content"], "v2");
        assert_eq!(value["mtimeMs"], 100_000);
        assert_eq!(value["updatedBy"], "user-1");
        // 列表行（无正文）与非 UTF-8 正文 → content=null。
        let mut list_row = row.clone();
        list_row.content = None;
        assert_eq!(note_json(&list_row)["content"], serde_json::Value::Null);
        let mut binary_row = row.clone();
        binary_row.content = Some(vec![0xff, 0xfe]);
        assert_eq!(note_json(&binary_row)["content"], serde_json::Value::Null);
        // 列表行 JSON：带 folder/pinned，无正文。
        let summary = note_summary_json(&list_row);
        assert_eq!(summary["folder"], "工作/项目");
        assert_eq!(summary["pinned"], true);
        assert!(summary.get("content").is_none());
    }

    #[test]
    fn 版本json契约() {
        let ver = crate::db::NoteVersion {
            note_id: "n-1".into(),
            rev: 4,
            title: "旧标题".into(),
            tags: r#"["甲"]"#.into(),
            folder: "工作".into(),
            content_hash: "hash".into(),
            body_blob_sha: String::new(),
            created_at: 100,
            content: Some("旧正文".as_bytes().to_vec()),
        };
        // 列表项：无 body 字段；createdAt 为 Unix 秒。
        let list = version_json(&ver, false);
        assert_eq!(list["rev"], 4);
        assert_eq!(list["tags"], json!(["甲"]));
        assert_eq!(list["folder"], "工作");
        assert_eq!(list["contentHash"], "hash");
        assert_eq!(list["createdAt"], 100);
        assert!(list.get("content").is_none());
        assert!(list.get("pinned").is_none());
        // 单版全文：content 内联；非 UTF-8 → null。
        let full = version_json(&ver, true);
        assert_eq!(full["content"], "旧正文");
        let mut binary = ver.clone();
        binary.content = Some(vec![0xff, 0xfe]);
        assert_eq!(
            version_json(&binary, true)["content"],
            serde_json::Value::Null
        );
        let mut missing = ver.clone();
        missing.content = None;
        assert_eq!(
            version_json(&missing, true)["content"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn 图片魔数嗅探只认安全格式() {
        assert_eq!(
            image_mime(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0]),
            Some("image/png")
        );
        assert_eq!(image_mime(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(image_mime(b"GIF89a...."), Some("image/gif"));
        let mut webp = b"RIFF\x00\x00\x00\x00WEBP".to_vec();
        webp.extend_from_slice(b"VP8 ");
        assert_eq!(image_mime(&webp), Some("image/webp"));
        // SVG/HTML/文本一律拒（防 XSS）；空与截断不 panic。
        assert_eq!(image_mime(b"<svg onload=alert(1)>"), None);
        assert_eq!(image_mime(b"<!DOCTYPE html>"), None);
        assert_eq!(image_mime(b"plain text"), None);
        assert_eq!(image_mime(&[]), None);
        assert_eq!(image_mime(b"RIFF"), None);
    }

    // ---- B3 任务2：IP 信任链 ----

    fn peer(ip: &str) -> SocketAddr {
        if ip.contains(':') {
            format!("[{ip}]:40000").parse().unwrap()
        } else {
            format!("{ip}:40000").parse().unwrap()
        }
    }

    fn xff(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", value.parse().unwrap());
        headers
    }

    #[test]
    fn 非回环对端xff伪造无效() {
        // 公网对端直连（无反代）：XFF 写什么都不可信，限流键必须落在真实 peer 上。
        let addr = peer("192.0.2.9");
        assert_eq!(client_ip(&xff("203.0.113.7"), &addr, &[]), "192.0.2.9");
        // 伪造回环/内网段同样无效。
        assert_eq!(client_ip(&xff("127.0.0.1"), &addr, &[]), "192.0.2.9");
        assert_eq!(
            client_ip(&xff("10.1.2.3, 192.168.0.1"), &addr, &[]),
            "192.0.2.9"
        );
        // 即使配了受信网段，非网段内的对端依旧忽略 XFF。
        let trusted = parse_trusted_proxies("10.0.0.0/8");
        assert_eq!(client_ip(&xff("203.0.113.7"), &addr, &trusted), "192.0.2.9");
    }

    #[test]
    fn 回环对端取最右未受信段() {
        let addr = peer("127.0.0.1");
        // append 语义：最左段可被客户端伪造，取最右未受信段才是真实客户端。
        assert_eq!(
            client_ip(&xff("1.2.3.4, 203.0.113.7"), &addr, &[]),
            "203.0.113.7"
        );
        // 受信网段内的代理段被跳过，继续向左。
        let trusted = parse_trusted_proxies("10.0.0.0/8");
        assert_eq!(
            client_ip(&xff("203.0.113.7, 10.0.0.1"), &addr, &trusted),
            "203.0.113.7"
        );
        // 单段正常反代形态。
        assert_eq!(client_ip(&xff("203.0.113.7"), &addr, &[]), "203.0.113.7");
    }

    #[test]
    fn xff缺失非法或全可信回落peer() {
        let addr = peer("127.0.0.1");
        assert_eq!(client_ip(&HeaderMap::new(), &addr, &[]), "127.0.0.1");
        assert_eq!(client_ip(&xff("garbage"), &addr, &[]), "127.0.0.1");
        assert_eq!(
            client_ip(&xff("203.0.113.7, garbage"), &addr, &[]),
            "127.0.0.1"
        );
        // 全段受信（回环链）→ 没有可归因的客户端，回落 peer。
        assert_eq!(client_ip(&xff("127.0.0.1, ::1"), &addr, &[]), "127.0.0.1");
    }

    #[test]
    fn v4映射回环归一后受信() {
        // 双栈监听下 peer 可能是 ::ffff:127.0.0.1——归一后仍是回环，XFF 才被采信。
        let addr = peer("::ffff:127.0.0.1");
        assert_eq!(client_ip(&xff("203.0.113.7"), &addr, &[]), "203.0.113.7");
        let addr = peer("::ffff:192.0.2.9");
        assert_eq!(client_ip(&xff("203.0.113.7"), &addr, &[]), "192.0.2.9");
    }

    #[test]
    fn 受信网段配置解析() {
        let trusted = parse_trusted_proxies("10.0.0.0/8, 192.168.1.5, 2001:db8::/32, bad/99, ,");
        assert_eq!(
            trusted,
            vec![
                ("10.0.0.0".parse().unwrap(), 8),
                ("192.168.1.5".parse().unwrap(), 32),
                ("2001:db8::".parse().unwrap(), 32),
            ]
        );
        assert!(parse_trusted_proxies("").is_empty());
        // 网段命中判定：边界内外。
        let net = parse_trusted_proxies("10.0.0.0/8");
        assert!(ip_trusted("10.255.0.1".parse().unwrap(), &net));
        assert!(!ip_trusted("11.0.0.1".parse().unwrap(), &net));
        // 回环恒受信，与配置无关。
        assert!(ip_trusted("::1".parse().unwrap(), &[]));
    }

    #[test]
    fn 限流桶阈值各自独立() {
        let limiter = AttemptLimiter::default();
        // 紧桶（ip/code/tok）：第 5 次失败即锁。
        for _ in 0..4 {
            limiter.fail("pair:ip:192.0.2.1");
        }
        assert!(limiter.check("pair:ip:192.0.2.1").is_ok());
        limiter.fail("pair:ip:192.0.2.1");
        assert!(limiter.check("pair:ip:192.0.2.1").is_err());
        // 用户名宽桶：5 次不锁，20 次才锁。
        for _ in 0..19 {
            limiter.fail_n("login-user:alice", ATTEMPT_USER_MAX_FAILS);
        }
        assert!(limiter.check("login-user:alice").is_ok());
        limiter.fail_n("login-user:alice", ATTEMPT_USER_MAX_FAILS);
        assert!(limiter.check("login-user:alice").is_err());
        // 全局闸：30 次才锁；成功兑换会清键。
        for _ in 0..29 {
            limiter.fail_n("pair:global", ATTEMPT_GLOBAL_MAX_FAILS);
        }
        assert!(limiter.check("pair:global").is_ok());
        limiter.pass("pair:global");
        limiter.fail_n("pair:global", ATTEMPT_GLOBAL_MAX_FAILS);
        assert!(limiter.check("pair:global").is_ok());
    }

    #[test]
    fn 版本戳运行时env优先() {
        // 唯一触碰 QX_COMMIT 的测试（env 是进程全局态，避免并行互扰）。
        std::env::set_var("QX_COMMIT", "abc1234");
        assert_eq!(commit_sha(), "abc1234");
        std::env::set_var("QX_COMMIT", "  ");
        // 空白 env 视同未设 → 回退编译期注入值（可能为空串，但不得 panic）。
        let fallback = commit_sha();
        assert_eq!(fallback, option_env!("QX_COMMIT_SHA").unwrap_or("").trim());
        std::env::remove_var("QX_COMMIT");
    }
}
