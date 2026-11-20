//! 集成测试（docs/19 §10）：本机回环起完整边缘，用真实 tungstenite 客户端扮演千寻实例，
//! hyper 客户端/裸 TCP 扮演浏览器——覆盖配对、舰队、cookie 路由、会话反代、SSE 流式、
//! **101 透传（spike 核心）**、多实例切换、抢占、治理与 Host 断言。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::response::Response;
use http_body_util::BodyExt;
use hyper::body::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use qx_server::db::Db;
use qx_server::governance::GovConfig;
use qx_server::hub::Hub;
use qx_server::protocol::{Frame, InstanceMeta, Role};
use qx_server::transport::{self, TunnelChannels};
use qx_server::tunnel::{self, HostAssert};
use qx_server::web::{self, EdgeState};

const PUBLIC_HOST: &str = "relay.example.com";

/// 生产链路冒烟（部署验收用；默认跳过）：
/// `QX_LIVE_URL=wss://host QX_LIVE_ID=… QX_LIVE_TOKEN=… cargo test live_真实服务器`
/// 验证 TLS + 反代 + WS 升级 + hello/welcome + 预置凭据全链路（不发业务流量）。
#[tokio::test]
async fn live_真实服务器握手() {
    let Ok(url) = std::env::var("QX_LIVE_URL") else {
        eprintln!("[跳过] 未设 QX_LIVE_URL");
        return;
    };
    let id = std::env::var("QX_LIVE_ID").expect("QX_LIVE_ID");
    let token = std::env::var("QX_LIVE_TOKEN").expect("QX_LIVE_TOKEN");
    let channels = transport::connect(&format!("{}/qx-ws", url.trim_end_matches('/')))
        .await
        .expect("连真实服务器（TLS+反代+WS 升级）");
    let TunnelChannels {
        ctrl_tx,
        mut ctrl_rx,
        ..
    } = channels;
    ctrl_tx
        .send(Frame::Hello {
            role: Role::Instance,
            instance_id: Some(id),
            instance_token: Some(token),
            device_token: None,
            meta: Some(InstanceMeta {
                qianxun: "deploy-check".into(),
                dsh: None,
                hostname: Some("deploy-check".into()),
            }),
        })
        .await
        .expect("发 hello");
    match tokio::time::timeout(Duration::from_secs(10), ctrl_rx.recv()).await {
        Ok(Some(Frame::Welcome { .. })) => {}
        other => panic!("welcome 未到达：{other:?}"),
    }
}

// ---------- 公共设施 ----------

struct Edge {
    addr: SocketAddr,
    state: Arc<EdgeState>,
    db: Arc<Db>,
}

async fn start_edge() -> Edge {
    start_edge_with(Duration::from_secs(60)).await
}

/// 起一条回环边缘，静默窗口由调用方指定（毫秒级，便于测心跳续期）。
async fn start_edge_with(silence: Duration) -> Edge {
    let db = Arc::new(Db::open_in_memory().expect("内存库"));
    let hub = Hub::with_silence(db.clone(), GovConfig::default(), silence);
    let state = Arc::new(EdgeState {
        hub,
        public_host: PUBLIC_HOST.into(),
        public_proto: "https",
        limiter: Arc::new(qx_server::web::AttemptLimiter::default()),
        trusted_proxies: Vec::new(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("端口");
    let addr = listener.local_addr().expect("地址");
    let serve_state = state.clone();
    tokio::spawn(async move {
        let _ = web::serve(listener, serve_state).await;
    });
    Edge { addr, state, db }
}

type HttpClient = hyper_util::client::legacy::Client<
    hyper_util::client::legacy::connect::HttpConnector,
    axum::body::Body,
>;

fn http_client() -> HttpClient {
    hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new()).build_http()
}

async fn request(
    client: &HttpClient,
    edge: &Edge,
    method: &str,
    path: &str,
    device_token: Option<&str>,
    iid: Option<&str>,
    body: Option<Vec<u8>>,
) -> (StatusCode, HeaderMap, Bytes) {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("http://{}{path}", edge.addr));
    let mut cookies = Vec::new();
    if let Some(token) = device_token {
        cookies.push(format!("qx_token={token}"));
    }
    if let Some(iid) = iid {
        cookies.push(format!("qx_iid={iid}"));
    }
    if !cookies.is_empty() {
        builder = builder.header(header::COOKIE, cookies.join("; "));
    }
    let body = body.map(axum::body::Body::from).unwrap_or_default();
    let response = client
        .request(builder.body(body).expect("请求合法"))
        .await
        .expect("请求成功");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读体")
        .to_bytes();
    (status, headers, bytes)
}

/// 假千寻：真实 WS 连到边缘 /qx-ws，hello 注册后把一个 axum Router 服务到 yamux 流上。
struct FakeInstance {
    #[allow(dead_code)]
    ctrl_tx: mpsc::Sender<Frame>,
    ctrl_rx: mpsc::Receiver<Frame>,
}

async fn register_instance(db: &Db, id: &str, name: &str) -> String {
    db.add_instance(id, name).expect("预置实例")
}

async fn fake_instance(
    edge: &Edge,
    id: &str,
    name: &str,
    token: &str,
    edge_secret: Option<&str>,
) -> FakeInstance {
    let channels: TunnelChannels = transport::connect(&format!("ws://{}/qx-ws", edge.addr))
        .await
        .expect("连边缘");
    let TunnelChannels {
        ctrl_tx,
        ctrl_rx,
        io,
    } = channels;
    ctrl_tx
        .send(Frame::Hello {
            role: Role::Instance,
            instance_id: Some(id.to_owned()),
            instance_token: Some(token.to_owned()),
            device_token: None,
            meta: Some(InstanceMeta {
                qianxun: "0.9.0-test".into(),
                dsh: Some("0.2.1".into()),
                hostname: Some(name.to_owned()),
            }),
        })
        .await
        .expect("发送 hello");
    if let Some(secret) = edge_secret {
        ctrl_tx
            .send(Frame::EdgeAuth {
                secret: secret.to_owned(),
            })
            .await
            .expect("发送边缘密钥");
    }

    let router = instance_router(name);
    let expected_host = PUBLIC_HOST.to_owned();
    tokio::spawn(async move {
        use tokio_util::compat::TokioAsyncReadCompatExt as _;
        let mut connection =
            yamux::Connection::new(io.compat(), yamux::Config::default(), yamux::Mode::Server);
        while let Ok(Some(stream)) = connection.next_stream().await {
            let service = HostAssert::new(router.clone(), expected_host.clone());
            tokio::spawn(tunnel::serve_stream(stream, service));
        }
    });
    FakeInstance { ctrl_tx, ctrl_rx }
}

fn instance_router(name: &str) -> axum::Router {
    let name = name.to_owned();
    axum::Router::new()
        .route(
            "/hello",
            axum::routing::get(move || {
                let name = name.clone();
                async move { format!("hello:{name}") }
            }),
        )
        .route("/dump", axum::routing::get(dump_headers))
        .route("/events", axum::routing::get(sse_events))
        .route("/slow-echo", axum::routing::post(slow_echo))
        .route("/switch", axum::routing::get(echo_upgrade))
}

async fn dump_headers(request: Request<axum::body::Body>) -> Response {
    let pick = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    axum::Json(serde_json::json!({
        "host": pick("host"),
        "device": pick("x-qx-device"),
        "edge": pick("x-qx-edge"),
    }))
    .into_response()
}

async fn sse_events() -> Response {
    let stream = futures_util::stream::unfold(0u8, |count| async move {
        if count >= 3 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        Some((
            Ok::<Bytes, std::io::Error>(Bytes::from(format!("data: n{count}\n\n"))),
            count + 1,
        ))
    });
    Response::builder()
        .status(200)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(axum::body::Body::from_stream(stream))
        .expect("builder")
}

async fn slow_echo(request: Request<axum::body::Body>) -> Response {
    let body = request
        .into_body()
        .collect()
        .await
        .expect("读体")
        .to_bytes();
    tokio::time::sleep(Duration::from_millis(300)).await;
    Response::builder()
        .status(200)
        .body(axum::body::Body::from(format!("len:{}", body.len())))
        .expect("builder")
}

async fn echo_upgrade(request: Request<axum::body::Body>) -> Response {
    // hyper 服务端把升级句柄预置在请求 extensions（axum WS 提取器同源）。
    let on_upgrade = request
        .extensions()
        .clone()
        .get::<hyper::upgrade::OnUpgrade>()
        .cloned();
    let mut response = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::UPGRADE, "websocket")
        .header(header::CONNECTION, "Upgrade")
        .body(axum::body::Body::empty())
        .expect("builder");
    let _ = &mut response;
    let Some(on_upgrade) = on_upgrade else {
        eprintln!("[实例] 请求未携带升级句柄");
        return response;
    };
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => {
                let mut io = hyper_util::rt::TokioIo::new(upgraded);
                let mut buf = vec![0u8; 4096];
                loop {
                    match io.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if io.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            Err(cause) => eprintln!("[实例] 升级失败: {cause}"),
        }
    });
    response
}

/// 配对（走隧道控制帧签发 + HTTP 兑换）→ 返回设备 token。
async fn pair_via_tunnel(instance: &mut FakeInstance, client: &HttpClient, edge: &Edge) -> String {
    // 等 welcome 到位（连接已建立）。
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(frame) = instance.ctrl_rx.recv().await {
            if matches!(frame, Frame::Welcome { .. }) {
                break;
            }
        }
    })
    .await
    .expect("等 welcome");
    instance
        .ctrl_tx
        .send(Frame::PairCreate)
        .await
        .expect("请求配对码");
    let code = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match instance.ctrl_rx.recv().await {
                Some(Frame::PairOffered { code, .. }) => return code,
                Some(_) => continue,
                None => panic!("隧道断开"),
            }
        }
    })
    .await
    .expect("等配对码");

    let response = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("http://{}/api/pair/submit", edge.addr))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(format!(
                    r#"{{"code":"{code}","name":"测试手机"}}"#
                )))
                .expect("请求"),
        )
        .await
        .expect("兑换");
    assert_eq!(response.status(), 200);
    let body: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.expect("体").to_bytes())
            .expect("json");
    body["token"].as_str().expect("token").to_owned()
}

// ---------- 测试 ----------

/// **spike 核心**：浏览器 →（边缘）→ 隧道 → 实例 Router 的 101 透传 + 双向字节回显。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spike_101透传与字节回显() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, Some("edge-secret-1")).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;

    // 裸 TCP 扮演浏览器发升级请求（host 故意乱写：边缘应结构性重写）。
    let mut sock = tokio::net::TcpStream::connect(edge.addr)
        .await
        .expect("连边缘");
    let request = format!(
        "GET /switch HTTP/1.1\r\nHost: evil.example.com\r\ncookie: qx_token={device}; qx_iid=i1\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    sock.write_all(request.as_bytes()).await.expect("发请求");
    let mut header_buf = vec![0u8; 2048];
    let mut header_len = 0;
    loop {
        let n = sock
            .read(&mut header_buf[header_len..])
            .await
            .expect("读响应头");
        header_len += n;
        let text = String::from_utf8_lossy(&header_buf[..header_len]);
        if text.contains("\r\n\r\n") || header_len == header_buf.len() {
            break;
        }
    }
    let head = String::from_utf8_lossy(&header_buf[..header_len]);
    assert!(head.starts_with("HTTP/1.1 101"), "应为 101：{head}");
    assert!(
        head.to_lowercase().contains("upgrade"),
        "应回升级头：{head}"
    );

    // 升级后的原始字节双向回显（spike 的核心断言：两跳升级桥活着）。
    sock.write_all(b"spike-echo-payload").await.expect("写");
    let mut echo = [0u8; 32];
    let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut echo))
        .await
        .expect("超时")
        .expect("读回显");
    assert_eq!(&echo[..n], b"spike-echo-payload");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 会话反代头部盖章与host重写() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, Some("edge-secret-1")).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;

    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/dump",
        Some(&device),
        Some("i1"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let dump: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(
        dump["host"], PUBLIC_HOST,
        "Host 被结构性重写（入站 evil/任意 host 无效）"
    );
    assert!(dump["device"].as_str().expect("str").starts_with("dev-"));
    assert_eq!(dump["edge"], "edge-secret-1", "边缘盖章随 EdgeAuth 生效");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse流式转发与interactive升格() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;

    let start = std::time::Instant::now();
    let (status, headers, body) = request(
        &client,
        &edge,
        "GET",
        "/events",
        Some(&device),
        Some("i1"),
        None,
    )
    .await;
    let elapsed = start.elapsed();
    assert_eq!(status, 200);
    assert!(headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .starts_with("text/event-stream"));
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("data: n0") && text.contains("data: n2"));
    assert!(
        elapsed >= Duration::from_millis(150),
        "应流式到达而非整块缓冲：{elapsed:?}"
    );

    // 指标：interactive 计数出现（SSE 升格）。
    let (status, _, metrics) = request(&client, &edge, "GET", "/metrics", None, None, None).await;
    assert_eq!(status, 200, "回环可读 metrics");
    assert!(String::from_utf8_lossy(&metrics).contains("class=\"interactive\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 多实例舰队与cookie切换() {
    let edge = start_edge().await;
    let token1 = register_instance(&edge.db, "i1", "书房主机").await;
    let token2 = register_instance(&edge.db, "i2", "客厅主机").await;
    let mut instance1 = fake_instance(&edge, "i1", "书房主机", &token1, None).await;
    let _instance2 = fake_instance(&edge, "i2", "客厅主机", &token2, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance1, &client, &edge).await;

    // 舰队：两台都在线（HTTP 投影 = fleet.get）。
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/api/fleet",
        Some(&device),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200);
    let fleet: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let instances = fleet["instances"].as_array().expect("数组");
    assert_eq!(instances.len(), 2);
    assert!(instances
        .iter()
        .all(|item| item["online"].as_bool().expect("bool")));

    // 入口设 cookie → 会话路由到 i1。
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/hello",
        Some(&device),
        Some("i1"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&body), "hello:书房主机");
    // 切换到 i2（cookie 覆写）。
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/hello",
        Some(&device),
        Some("i2"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&body), "hello:客厅主机");

    // 实例离线 → 502 + Retry-After（i2 尚连着，拔 i1 不方便——用不存在的 cookie 验证路由键校验）。
    let (status, _, _) = request(&client, &edge, "GET", "/hello", None, Some("i1"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "无设备凭据 401");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 实例离线返回502() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        "/hello",
        Some(&device),
        Some("i2"),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_GATEWAY,
        "cookie 指向未连接实例 → 502"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 心跳续期_有心跳的实例不该被踢() {
    // 静默窗口 300ms，心跳每 100ms 一个（窗口的 1/3），总共跑 4 倍窗口。
    //
    // 回归的是这么个 bug：静默判定原先写成一个固定 ticker，每 60s 无条件
    // 断链且从不因收到帧而续期，于是心跳再勤也照样整分钟掉一次线，
    // 线上表现为实例在控制台 1/1 与 0/1 之间来回跳。
    let silence = Duration::from_millis(300);
    let edge = start_edge_with(silence).await;
    let token = register_instance(&edge.db, "i-hb", "心跳机").await;
    let mut instance = fake_instance(&edge, "i-hb", "心跳机", &token, None).await;

    // 先吃掉 welcome。
    match tokio::time::timeout(silence, instance.ctrl_rx.recv())
        .await
        .expect("welcome 不该超时")
    {
        Some(Frame::Welcome { .. }) => {}
        other => panic!("第一帧应是 welcome，实际 {other:?}"),
    }

    let beat = silence / 3;
    let mut beats = 0usize;
    let deadline = tokio::time::Instant::now() + silence * 4;
    while tokio::time::Instant::now() < deadline {
        instance.ctrl_tx.send(Frame::Ping).await.expect("发心跳");
        beats += 1;
        match tokio::time::timeout(beat * 3, instance.ctrl_rx.recv()).await {
            Ok(Some(Frame::Pong)) => {}
            Ok(Some(Frame::Welcome { .. })) => {}
            // 控制通道被关 = 服务端主动踢了这条连接，正是那个 bug 的表现。
            Ok(Some(other)) => panic!("第 {beats} 轮收到意外帧：{other:?}"),
            Ok(None) => panic!("第 {beats} 个心跳前连接就被踢了：静默续期没生效"),
            Err(_) => panic!("第 {beats} 个心跳没等到 pong：链路已经断了"),
        }
    }

    assert!(beats >= 8, "心跳次数太少，没覆盖住窗口：{beats}");
    let fleet = edge.state.hub.fleet();
    assert!(
        fleet.iter().any(|i| i.id == "i-hb" && i.online),
        "有心跳的实例应仍然在线，实际 {fleet:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 静默超时_不心跳的实例会被踢() {
    // 与上一个测试配对：确认续期不是把超时整个关掉了——
    // 真的一直不说话，窗口一过照样得断。
    let silence = Duration::from_millis(300);
    let edge = start_edge_with(silence).await;
    let token = register_instance(&edge.db, "i-quiet", "哑巴机").await;
    let mut instance = fake_instance(&edge, "i-quiet", "哑巴机", &token, None).await;

    let _ = tokio::time::timeout(silence, instance.ctrl_rx.recv())
        .await
        .expect("welcome 不该超时");

    // 一个窗口之后就该被清理掉。
    let start = tokio::time::Instant::now();
    if let Ok(Some(Frame::Welcome { .. })) =
        tokio::time::timeout(silence * 6, instance.ctrl_rx.recv()).await
    {
        panic!("还在发帧");
    }
    assert!(
        start.elapsed() >= silence,
        "踢得太早：{:?}ms 窗口却 {:?}ms 就断了",
        silence.as_millis(),
        start.elapsed().as_millis()
    );

    // 等 hub 完成注销。
    for _ in 0..40 {
        if !edge
            .state
            .hub
            .fleet()
            .iter()
            .any(|i| i.id == "i-quiet" && i.online)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("静默超时后实例仍挂在 hub 上");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 同名实例抢占旧连接让位() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut old = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut old, &client, &edge).await;

    // 第二条连接用同一实例身份接入 → 抢占。
    let new = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    // 旧连接的控制通道应关闭（服务端替换 + 关旧隧道）。
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match old.ctrl_rx.recv().await {
                Some(Frame::Welcome { .. }) => continue,
                Some(_) => continue,
                None => return true,
            }
        }
    })
    .await;
    assert!(closed.unwrap_or(false), "旧连接应被关闭");

    // 新连接照常服务，舰队保持在线。
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/hello",
        Some(&device),
        Some("i1"),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&body), "hello:书房主机");
    drop(new);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page整页40连发一次通过() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;

    let mut jobs = Vec::new();
    for _ in 0..40 {
        let client = client.clone();
        let edge_addr = edge.addr;
        let device = device.clone();
        jobs.push(tokio::spawn(async move {
            let builder = Request::builder()
                .uri(format!("http://{edge_addr}/hello"))
                .header(header::COOKIE, format!("qx_token={device}; qx_iid=i1"));
            let response = client
                .request(builder.body(axum::body::Body::empty()).expect("请求"))
                .await
                .expect("发");
            response.status()
        }));
    }
    let statuses: Vec<StatusCode> = futures_util::future::join_all(jobs)
        .await
        .into_iter()
        .map(|result| result.expect("任务"))
        .collect();
    assert!(
        statuses.iter().all(|status| *status == StatusCode::OK),
        "整页加载应一次通过：{statuses:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk并发上限第三条被拒() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;

    let body = vec![7u8; 300 * 1024]; // >256KiB → bulk
    let mut jobs = Vec::new();
    for _ in 0..3 {
        let client = client.clone();
        let edge_addr = edge.addr;
        let device = device.clone();
        let body = body.clone();
        jobs.push(tokio::spawn(async move {
            let builder = Request::builder()
                .method("POST")
                .uri(format!("http://{edge_addr}/slow-echo"))
                .header(header::COOKIE, format!("qx_token={device}; qx_iid=i1"));
            let status = match client
                .request(builder.body(axum::body::Body::from(body)).expect("请求"))
                .await
            {
                Ok(response) => response.status(),
                // 服务端提前 503 断流时，hyper 客户端会以错误收场——按被拒计。
                Err(_) => StatusCode::SERVICE_UNAVAILABLE,
            };
            status
        }));
    }
    let statuses: Vec<StatusCode> = futures_util::future::join_all(jobs)
        .await
        .into_iter()
        .map(|result| result.expect("任务"))
        .collect();
    let ok = statuses
        .iter()
        .filter(|status| **status == StatusCode::OK)
        .count();
    let busy = statuses
        .iter()
        .filter(|status| **status == StatusCode::SERVICE_UNAVAILABLE)
        .count();
    assert_eq!(
        (ok, busy),
        (2, 1),
        "bulk 并发 2：两条通过、第三条 503：{statuses:?}"
    );
}

/// 实例侧 Host 断言（docs/19 §4.3 双保险的另一半）：绕过边缘直连隧道发伪造 Host → 400。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 伪造host在实例侧被结构性拒绝() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let _device = pair_via_tunnel(&mut instance, &client, &edge).await;

    let stream = edge.state.hub.open_stream("i1").await.expect("实例在线");
    let request = Request::builder()
        .method("GET")
        .uri("/hello")
        .header(header::HOST, "127.0.0.1:23090") // 伪造回环 authority
        .body(axum::body::Body::empty())
        .expect("请求");
    let response = tunnel::round_trip(stream, request).await.expect("往返");
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "伪造 Host 必须 400"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 配对码错误与未配对访问() {
    let edge = start_edge().await;
    let client = http_client();

    // 错误配对码 → 403。
    let response = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("http://{}/api/pair/submit", edge.addr))
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"code":"DEADBEEF","name":"x"}"#))
                .expect("请求"),
        )
        .await
        .expect("发");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // 未配对访问根路径 → 登录页（域名门面 = 管理面入口；配对入口在登录页页脚）。
    let (status, headers, _) = request(&client, &edge, "GET", "/", None, None, None).await;
    assert!(status.is_redirection(), "应重定向：{status}");
    assert!(headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("/login"));
}

/// 手机会话入口 /api/enter：设备 token → HttpOnly Cookie → 反代可用。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 设备enter换cookie后反代通() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i1", "书房主机").await;
    let mut instance = fake_instance(&edge, "i1", "书房主机", &token, None).await;
    let client = http_client();
    let device = pair_via_tunnel(&mut instance, &client, &edge).await;

    // enter：token（+iid）→ 两条 HttpOnly cookie。
    let (status, headers, body) = json_post(
        &client,
        &edge,
        "/api/enter",
        None,
        serde_json::json!({"token": device, "iid": "i1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enter 响应：{body:?}");
    let set_cookies: Vec<String> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect();
    assert!(set_cookies
        .iter()
        .any(|c| c.starts_with("qx_token=") && c.contains("HttpOnly")));
    assert!(set_cookies.iter().any(|c| c.starts_with("qx_iid=i1")));

    // 用换来的 cookie 直接反代（不再手拼 cookie）。
    let cookie = set_cookies
        .iter()
        .map(|c| c.split(';').next().unwrap_or_default().to_owned())
        .collect::<Vec<_>>()
        .join("; ");
    let response = client
        .request(
            Request::builder()
                .uri(format!("http://{}/hello", edge.addr))
                .header(header::COOKIE, &cookie)
                .body(axum::body::Body::empty())
                .expect("请求"),
        )
        .await
        .expect("发");
    assert_eq!(response.status(), StatusCode::OK);

    // 无效 token → 401。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/api/enter",
        None,
        serde_json::json!({"token": "not-a-token"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 实例入口设cookie并重定向() {
    let edge = start_edge().await;
    let client = http_client();
    let (status, headers, _) =
        request(&client, &edge, "GET", "/i/pc-1234/", None, None, None).await;
    assert_eq!(status, StatusCode::FOUND);
    let cookie = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        cookie.contains("qx_iid=pc-1234"),
        "cookie 应写入实例 id：{cookie}"
    );
    assert!(cookie.to_lowercase().contains("httponly"));
}

/// 回归：`/i/{iid}/{*rest}` 深链接曾整条 500。
///
/// 三条路由共用一个处理器，而处理器早先只声明 `Path<String>`（一个参数），
/// axum 在运行期拒绝抽取两个参数的请求。首页因为不带 rest 段侥幸能用，
/// 于是「手机上打开没问题、收藏的深链接全是 500」这种组合能长期存活。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 实例入口深链接不再500() {
    let edge = start_edge().await;
    let client = http_client();

    for path in [
        "/i/pc-1234",
        "/i/pc-1234/",
        "/i/pc-1234/assets/index.js",
        "/i/pc-1234/qx-mobile/bootstrap.js",
        "/i/pc-1234/a/b/c.css",
    ] {
        let (status, headers, _) = request(&client, &edge, "GET", path, None, None, None).await;
        assert_eq!(
            status,
            StatusCode::FOUND,
            "深链接 {path} 不该 500（got {status}）"
        );
        assert!(
            headers
                .get(header::SET_COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .contains("qx_iid=pc-1234"),
            "{path} 应写入实例 cookie"
        );
    }
}

/// 深链接要落到对应路径，且 query 保留（DSH Web 靠 ?token= 鉴权）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 实例入口深链接保留路径与查询串() {
    let edge = start_edge().await;
    let client = http_client();

    let cases = [
        ("/i/pc-1234/assets/index.js", "/assets/index.js"),
        ("/i/pc-1234/", "/"),
        ("/i/pc-1234", "/"),
        ("/i/pc-1234/?token=abc-123", "/?token=abc-123"),
        ("/i/pc-1234/x/y?a=1&b=2", "/x/y?a=1&b=2"),
    ];
    for (path, want) in cases {
        let (status, headers, _) = request(&client, &edge, "GET", path, None, None, None).await;
        assert_eq!(status, StatusCode::FOUND, "{path} 应当重定向");
        let location = headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert_eq!(location, want, "{path} 的跳转目标不对");
    }
}

/// 回归：24h 计量窗口差一格，**当前这一小时**的数据落在窗口外。
///
/// 早先 `since_bucket = hour_bucket(now - 24*3600)` 配 `0..24` 的偏移，
/// 窗口实际是 [now-24h, now-1h]。刚部署完库里已有真实流量时，
/// 控制台的 bytes24h 与 24 根柱子全是 0，非要等下一个整点才冒出来。
///
/// 这里造一条「当前小时桶」的行，再从真实的 console API 读回来断言它
/// 必须被计入——测行为，而不是测那几行桶算术。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 计量窗口包含当前小时() {
    let edge = start_edge().await;
    edge.db.add_user("admin", "pass-123456").expect("预置用户");
    edge.db
        .add_device("dev-metric", "计量机", "dv_metric_token")
        .expect("设备入库");
    let client = http_client();

    let current_bucket = qx_server::db::unix_now().div_euclid(3600) * 3600;
    edge.db
        .flush_metrics(&[qx_server::db::MetricRow {
            bucket: current_bucket,
            instance_id: "pc-1234".to_owned(),
            device_id: "dev-metric".to_owned(),
            class: "page".to_owned(),
            bytes: 107_892,
            rejected: 0,
            shed: 0,
        }])
        .expect("计量落库");

    let (status, headers, _) = json_post(
        &client,
        &edge,
        "/console/api/login",
        None,
        serde_json::json!({"username": "admin", "password": "pass-123456"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let session = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(|raw| raw.split(';').next().unwrap_or("").to_owned())
        .expect("会话 cookie");

    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = String::from_utf8(body.to_vec()).expect("utf8");

    assert!(
        payload.contains("\"bytes24h\":107892"),
        "当前小时的字节没被算进 bytes24h：{payload}"
    );

    // 24 根柱子要有 24 项、其中一根非零、且求和等于 bytes24h。
    let at = payload.find("\"shape\":[").expect("设备带 shape 数组");
    let tail = &payload[at + "\"shape\":[".len()..];
    let end = tail.find(']').expect("shape 数组闭合");
    let numbers: Vec<i64> = tail[..end]
        .split(',')
        .filter_map(|piece| piece.trim().parse::<i64>().ok())
        .collect();
    assert_eq!(numbers.len(), 24, "应有 24 根柱子，实际 {}", numbers.len());
    assert!(
        numbers.iter().sum::<i64>() == 107_892,
        "柱子和应等于 bytes24h：{numbers:?}"
    );
}

// ---------- 管理面 /console ----------

/// 登录 → 会话 → 设备列表 → 发码 → 手机兑换 → 吊销 → 登出，全链闭环。
#[tokio::test]
async fn 控制台登录闭环与设备治理() {
    let edge = start_edge().await;
    edge.db.add_user("admin", "pass-123456").expect("预置用户");
    let client = http_client();

    // 未登录 → 401。
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 错密码 → 401（不泄露账号存在性）。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/login",
        None,
        serde_json::json!({"username": "admin", "password": "wrong"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 正确登录 → 200 + 会话 cookie。
    let (status, headers, _) = json_post(
        &client,
        &edge,
        "/console/api/login",
        None,
        serde_json::json!({"username": "admin", "password": "pass-123456"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cookie_header = headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(
        cookie_header.starts_with("qx_session="),
        "会话 cookie：{cookie_header}"
    );
    assert!(cookie_header.contains("HttpOnly"));
    let session = cookie_header
        .split(';')
        .next()
        .unwrap_or_default()
        .to_owned();

    // 带会话取设备列表（空）。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        String::from_utf8_lossy(&body).contains("\"devices\":[]"),
        "初始空列表"
    );

    // 发码：12 位大写 hex + 配对链接。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "POST",
        "/console/api/devices/pair",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let offered: serde_json::Value = serde_json::from_slice(&body).expect("发码响应");
    let code = offered["code"].as_str().unwrap_or_default().to_owned();
    assert_eq!(code.len(), 12, "48bit 码：{code}");
    assert!(code
        .chars()
        .all(|ch| ch.is_ascii_digit() || ch.is_ascii_uppercase()));
    assert!(offered["pairUrl"]
        .as_str()
        .unwrap_or_default()
        .contains("/qx-pair?code="));

    // 手机兑换该码 → 设备 token。
    let (status, _, body) = json_post(
        &client,
        &edge,
        "/api/pair/submit",
        None,
        serde_json::json!({"code": code, "name": "测试手机"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let paired: serde_json::Value = serde_json::from_slice(&body).expect("兑换响应");
    let device_token = paired["token"].as_str().unwrap_or_default().to_owned();
    assert!(!device_token.is_empty());

    // 设备列表出现新设备；吊销后 revoked=true。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("测试手机"));
    let device_id = paired["deviceId"].as_str().unwrap_or_default().to_owned();
    // 配对弹层的状态机：兑换后必须能查到「used + 设备名」（docs/20 §4.4）。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/devices/pair/status?code={code}"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pair_state: serde_json::Value = serde_json::from_slice(&body).expect("状态响应");
    assert_eq!(pair_state["status"], "used");
    assert_eq!(pair_state["deviceName"], "测试手机");

    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "POST",
        &format!("/console/api/devices/{device_id}/revoke"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        String::from_utf8_lossy(&body).contains("\"revoked\":true"),
        "吊销可见"
    );

    // 恢复：同一枚凭据必须直接重新可用（撤销 toast 的前提）。
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "POST",
        &format!("/console/api/devices/{device_id}/restore"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("\"revoked\":false"));

    // 概览与审计：控制台另两页的数据面，一页一次请求。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/overview",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let overview: serde_json::Value = serde_json::from_slice(&body).expect("概览响应");
    assert!(overview["kpi"]["activeDevices"].as_i64().is_some());
    assert!(overview["traffic"]["interactive"].as_array().is_some());

    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/audit?type=pair",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit: serde_json::Value = serde_json::from_slice(&body).expect("审计响应");
    let events = audit["events"].as_array().expect("事件数组");
    assert!(!events.is_empty(), "配对事件已写入审计");
    assert!(events.iter().all(|event| event["event"]
        .as_str()
        .is_some_and(|name| name.starts_with("pair"))));

    // CSV 导出与 JSON 同源。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/audit.csv?type=pair",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).starts_with("time,event,instance,device,detail"));

    // 内嵌控制台：没跑 build:console 时给 503 而不是空白 200（docs/20 §7.4）。
    let (status, _, shell) =
        request_with_session(&client, &edge, "GET", "/console", "", None).await;
    assert!(
        status == StatusCode::OK || status == StatusCode::SERVICE_UNAVAILABLE,
        "控制台要么可用要么明说没构建，得到 {status}"
    );
    if status == StatusCode::OK {
        assert!(
            String::from_utf8_lossy(&shell).contains("<div id=\"app\">"),
            "内嵌壳是 SPA 入口"
        );
    }

    // 登出 → 会话失效。
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "POST",
        "/console/api/logout",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/devices",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 登录爆破：5 次失败 → 锁定（正确密码也 429）。
#[tokio::test]
async fn 登录失败锁定() {
    let edge = start_edge().await;
    edge.db.add_user("admin", "pass-123456").expect("预置用户");
    let client = http_client();
    for _ in 0..5 {
        let (status, _, _) = json_post(
            &client,
            &edge,
            "/console/api/login",
            None,
            serde_json::json!({"username": "admin", "password": "wrong"}),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // 第 6 次：密码正确也 429（IP 键已锁）。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/login",
        None,
        serde_json::json!({"username": "admin", "password": "pass-123456"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

/// 配对码兑换爆破：5 次错码 → 第 6 次 429。
#[tokio::test]
async fn 配对兑换限流() {
    let edge = start_edge().await;
    let client = http_client();
    for _ in 0..5 {
        let (status, _, _) = json_post(
            &client,
            &edge,
            "/api/pair/submit",
            None,
            serde_json::json!({"code": "DEADBEEF0000"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "错码本身是 403");
    }
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/api/pair/submit",
        None,
        serde_json::json!({"code": "DEADBEEF0000"}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "第 6 次被限流");
}

/// 登录控制台并返回会话 cookie（断开测试用；每个测试自带全新 edge）。
async fn console_session(client: &HttpClient, edge: &Edge) -> String {
    edge.db.add_user("admin", "pass-123456").expect("预置用户");
    let (status, headers, _) = json_post(
        client,
        edge,
        "/console/api/login",
        None,
        serde_json::json!({"username": "admin", "password": "pass-123456"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    headers
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// 控制台断开：未登录 401 → 断开在线实例 → 控制通道真关 + 舰队离线 + 审计；
/// 再断 / 未知实例 → 404（docs/34 §3 设备治理 P0 真·断开）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 控制台断开在线实例并留审计() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i-disc", "主机待断").await;
    let mut instance = fake_instance(&edge, "i-disc", "主机待断", &token, None).await;
    let client = http_client();
    let _ = wait_welcome(&mut instance).await;

    // 未登录 → 401。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-disc/disconnect",
        None,
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = console_session(&client, &edge).await;

    // 断开 → 200，控制通道应真的关闭（不是只弹个提示）。
    let (status, _, body) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-disc/disconnect",
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), "{\"ok\":true}");
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match instance.ctrl_rx.recv().await {
                Some(_) => continue,
                None => return true,
            }
        }
    })
    .await;
    assert!(closed.unwrap_or(false), "断开后控制通道应被关闭");

    // 等 hub 完成注销 → 舰队离线。
    for _ in 0..40 {
        if !edge
            .state
            .hub
            .fleet()
            .iter()
            .any(|i| i.id == "i-disc" && i.online)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !edge
            .state
            .hub
            .fleet()
            .iter()
            .any(|i| i.id == "i-disc" && i.online),
        "断开后舰队应离线"
    );

    // 审计：instance.disconnect 带 via=console，落「实例」筛选。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/audit?type=instance",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("instance.disconnect"), "审计应记断开：{text}");
    assert!(
        text.contains("\"via\":\"console\""),
        "来源应是控制台：{text}"
    );

    // 已离线再断 / 未知实例 → 404。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-disc/disconnect",
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-nope/disconnect",
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// 断开 ≠ 吊销：凭据仍有效，实例用同一 token 重连即可恢复在线
/// （docs/34 §4.2 二次确认文案「客户端可能自动重连」的服务端依据）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 控制台断开后实例可重连() {
    let edge = start_edge().await;
    let token = register_instance(&edge.db, "i-back", "主机回连").await;
    let mut first = fake_instance(&edge, "i-back", "主机回连", &token, None).await;
    let client = http_client();
    let _ = wait_welcome(&mut first).await;
    let session = console_session(&client, &edge).await;

    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-back/disconnect",
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 等旧连接真退出并注销，再重连（避免与旧会话退出竞态）。
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match first.ctrl_rx.recv().await {
                Some(_) => continue,
                None => return true,
            }
        }
    })
    .await;
    assert!(closed.unwrap_or(false), "断开后旧连接应关闭");
    for _ in 0..40 {
        if !edge
            .state
            .hub
            .fleet()
            .iter()
            .any(|i| i.id == "i-back" && i.online)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 同一 token 重连 → Welcome → 重新在线。
    let mut second = fake_instance(&edge, "i-back", "主机回连", &token, None).await;
    let _ = wait_welcome(&mut second).await;
    assert!(
        edge.state
            .hub
            .fleet()
            .iter()
            .any(|i| i.id == "i-back" && i.online),
        "断开后应能用原凭据重连"
    );
    drop(first);
    drop(second);
}

/// JSON POST 帮手（Content-Type: application/json）。
async fn json_post(
    client: &HttpClient,
    edge: &Edge,
    path: &str,
    session: Option<&str>,
    payload: serde_json::Value,
) -> (StatusCode, HeaderMap, Bytes) {
    let body = payload.to_string().into_bytes();
    request_with_session(
        client,
        edge,
        "POST",
        path,
        session.unwrap_or(""),
        Some(body),
    )
    .await
}

/// 带会话 cookie 的请求。
async fn request_with_session(
    client: &HttpClient,
    edge: &Edge,
    method: &str,
    path: &str,
    session: &str,
    body: Option<Vec<u8>>,
) -> (StatusCode, HeaderMap, Bytes) {
    let builder = Request::builder()
        .method(method)
        .uri(format!("http://{}{path}", edge.addr))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, session);
    let body = body.map(axum::body::Body::from).unwrap_or_default();
    let response = client
        .request(builder.body(body).expect("请求合法"))
        .await
        .expect("请求成功");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读体")
        .to_bytes();
    (status, headers, bytes)
}

// ---- R5 信箱（mail.*）----

/// 等 Welcome 并丢弃之前的帧，返回 welcome.features（信箱测试要确认 mailbox 在列）。
async fn wait_welcome(instance: &mut FakeInstance) -> Vec<String> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match instance.ctrl_rx.recv().await {
                Some(Frame::Welcome { features, .. }) => return features,
                Some(_) => continue,
                None => panic!("隧道断开"),
            }
        }
    })
    .await
    .expect("等 welcome")
}

/// 收一帧并断言是 MailPush，返回 (id, from, kind)。
async fn wait_mail_push(instance: &mut FakeInstance) -> (String, String, String) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match instance.ctrl_rx.recv().await {
                Some(Frame::MailPush { id, from, kind, .. }) => return (id, from, kind),
                Some(_) => continue,
                None => panic!("隧道断开"),
            }
        }
    })
    .await
    .expect("等 MailPush")
}

/// 断言乙机重连后短暂窗口内没有补投帧（已 ack/已 delivered 的件不重投）。
async fn assert_no_redelivery(instance: &mut FakeInstance) {
    let leak = tokio::time::timeout(Duration::from_millis(500), instance.ctrl_rx.recv()).await;
    assert!(leak.is_err(), "不应收到补投帧，收到 {leak:?}");
}

/// 收一帧并断言是 MailBoxed，返回 items。
async fn wait_mail_boxed(instance: &mut FakeInstance) -> Vec<qx_server::protocol::MailItem> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match instance.ctrl_rx.recv().await {
                Some(Frame::MailBoxed { items }) => return items,
                Some(_) => continue,
                None => panic!("隧道断开"),
            }
        }
    })
    .await
    .expect("等 MailBoxed")
}

/// 轮询直到目标信箱清空（服务端已处理 ack），2s 上限。
async fn wait_mailbox_drained(db: &Db, to: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !db.mail_unacked(to).is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ack 未在 2s 内落库");
}

#[tokio::test]
async fn mail在线投递ack与重连不重投() {
    let edge = start_edge().await;
    let token_b = register_instance(&edge.db, "pc-b", "乙机").await;

    let mut b = fake_instance(&edge, "pc-b", "乙机", &token_b, None).await;
    let features = wait_welcome(&mut b).await;
    assert!(
        features.iter().any(|f| f == "mailbox"),
        "welcome.features 应含 mailbox，实际 {features:?}"
    );

    let token_a = register_instance(&edge.db, "pc-a", "甲机").await;
    let mut a = fake_instance(&edge, "pc-a", "甲机", &token_a, None).await;
    let _ = wait_welcome(&mut a).await;

    // 甲机在线发信 → 乙机在线 → 应即时 MailPush（不是 Boxed）。
    a.ctrl_tx
        .send(Frame::MailSend {
            to: "pc-b".into(),
            kind: "chat".into(),
            payload: serde_json::json!({ "text": "你好" }),
        })
        .await
        .expect("发 mail.send");
    let (id, from, kind) = wait_mail_push(&mut b).await;
    assert_eq!(from, "pc-a");
    assert_eq!(kind, "chat");

    // 乙机 ack → 等服务端落库（ack 是异步帧，不能假定发完即生效）。
    b.ctrl_tx
        .send(Frame::MailAck { ids: vec![id] })
        .await
        .expect("发 mail.ack");
    wait_mailbox_drained(&edge.db, "pc-b").await;
    // 重连后已 ack 的件不应重投。
    b.ctrl_rx.close();
    drop(b);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut b2 = fake_instance(&edge, "pc-b", "乙机", &token_b, None).await;
    let _ = wait_welcome(&mut b2).await;
    assert_no_redelivery(&mut b2).await;
}

#[tokio::test]
async fn mail离线暂存重连boxed重投直到ack() {
    let edge = start_edge().await;
    let token_b = register_instance(&edge.db, "pc-b", "乙机").await;

    // 乙机不在线，甲机发信 → 落 outbox 暂存。
    let token_a = register_instance(&edge.db, "pc-a", "甲机").await;
    let mut a = fake_instance(&edge, "pc-a", "甲机", &token_a, None).await;
    let _ = wait_welcome(&mut a).await;
    a.ctrl_tx
        .send(Frame::MailSend {
            to: "pc-b".into(),
            kind: "task".into(),
            payload: serde_json::json!({ "title": "离线件" }),
        })
        .await
        .expect("发 mail.send");

    // 乙机上线 → welcome 后应立即收到 MailBoxed 补投。
    let mut b = fake_instance(&edge, "pc-b", "乙机", &token_b, None).await;
    let boxed = wait_mail_boxed(&mut b).await;
    assert_eq!(boxed.len(), 1, "离线期间恰好一封");
    assert_eq!(boxed[0].from, "pc-a");
    assert_eq!(boxed[0].kind, "task");

    // 未 ack 就断线重连：at-least-once——同一封必须再投（不丢信）。
    b.ctrl_rx.close();
    drop(b);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut b2 = fake_instance(&edge, "pc-b", "乙机", &token_b, None).await;
    let boxed2 = wait_mail_boxed(&mut b2).await;
    assert_eq!(boxed2.len(), 1, "未 ack 的件重连必须重投");
    assert_eq!(boxed2[0].id, boxed[0].id, "重投的是同一封");

    // 这次 ack 并等落库 → 再重连不再投。
    b2.ctrl_tx
        .send(Frame::MailAck {
            ids: vec![boxed2[0].id.clone()],
        })
        .await
        .expect("发 mail.ack");
    wait_mailbox_drained(&edge.db, "pc-b").await;
    b2.ctrl_rx.close();
    drop(b2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut b3 = fake_instance(&edge, "pc-b", "乙机", &token_b, None).await;
    let _ = wait_welcome(&mut b3).await;
    assert_no_redelivery(&mut b3).await;
}

#[tokio::test]
async fn mail未知目标回error帧() {
    let edge = start_edge().await;
    let token_a = register_instance(&edge.db, "pc-a", "甲机").await;
    let mut a = fake_instance(&edge, "pc-a", "甲机", &token_a, None).await;
    let _ = wait_welcome(&mut a).await;

    a.ctrl_tx
        .send(Frame::MailSend {
            to: "no-such".into(),
            kind: "chat".into(),
            payload: serde_json::json!({}),
        })
        .await
        .expect("发 mail.send");
    let err = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match a.ctrl_rx.recv().await {
                Some(Frame::Error { code, .. }) => return code,
                Some(_) => continue,
                None => panic!("隧道断开"),
            }
        }
    })
    .await
    .expect("等 Error");
    assert_eq!(err, "unknown_target");
}

#[tokio::test]
async fn 同步前缀未匹配路径直接404不代理() {
    // BUG-2 完整闭环：/api/sync、/api/notes、/api/kv 前缀下未匹配的路径
    // 必须在边缘直接 404，绝不能 fallback 代理到在线 PC 得假 200。
    let edge = start_edge().await;
    let client = http_client();
    // 形态完全不匹配（axum 路由树上查不到）→ fallback → 404 守卫拦截。
    // 故意不带任何鉴权——404 守卫在鉴权之前，未匹配路径一律 404。
    let cases = [
        "GET /api/sync/notes/a/b/c", // 3 段 note（合法只有 /api/notes/{id}）
        "GET /api/sync/nope",        // sync 未知子路径
        "PUT /api/kv/ns/key/extra",  // 3 段 kv（合法只有 2 段）
    ];
    for case in cases {
        let (method, path) = case.split_once(' ').expect("用例格式");
        let builder = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", edge.addr));
        let response = client
            .request(builder.body(axum::body::Body::empty()).expect("请求合法"))
            .await
            .expect("请求成功");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("读体")
            .to_bytes();
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{case} 应 404，实际 {status} body={}",
            String::from_utf8_lossy(&body)
        );
        assert!(
            !body.starts_with(b"<"),
            "{case} 返回了 HTML（说明代理到了 PC）: {}",
            String::from_utf8_lossy(&body)
        );
    }
    // 对照一：路径命中注册路由但方法不匹配 → axum 直接 405（不进 fallback，
    // 同样不会代理到 PC，行为正确）。合法路由不被守卫误伤——无鉴权时是
    // 401（鉴权层拒绝）而非 404。
    let not_404 = [
        "GET /api/notes/whatever", // B4 已注册 GET 路由，无鉴权 → 401
        "GET /api/kv/a/b",         // kv 无 GET 路由 → 405
        "GET /api/sync/changes",   // 注册路由，无鉴权 → 401
        "PUT /api/notes/n1",       // 注册路由，无鉴权 → 401
        "PUT /api/kv/ns/key",      // 注册路由，无鉴权 → 401
    ];
    for case in not_404 {
        let (method, path) = case.split_once(' ').expect("用例格式");
        let builder = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", edge.addr));
        let response = client
            .request(builder.body(axum::body::Body::empty()).expect("请求合法"))
            .await
            .expect("请求成功");
        let status = response.status();
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "{case} 是注册路由形态，不应被 404 守卫拦截"
        );
        assert_ne!(status, StatusCode::OK, "{case} 不应在未鉴权时得到 200");
    }
}

// ---- B1 控制台笔记（docs/34 §3.1：console 是第四个同步客户端，写走同一套 CAS）----

/// 原始字节上传（blob 端点收 raw bytes，不是 JSON 包装）。
async fn raw_upload(
    client: &HttpClient,
    edge: &Edge,
    path: &str,
    session: &str,
    bytes: Vec<u8>,
) -> (StatusCode, HeaderMap, Bytes) {
    let builder = Request::builder()
        .method("POST")
        .uri(format!("http://{}{path}", edge.addr))
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::COOKIE, session);
    let response = client
        .request(
            builder
                .body(axum::body::Body::from(bytes))
                .expect("请求合法"),
        )
        .await
        .expect("请求成功");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读体")
        .to_bytes();
    (status, headers, bytes)
}

/// console 笔记全生命周期：新建→读→CAS 更新→409 冲突全文→搜索/标签→
/// 软删→回收站→恢复→审计；未登录 401、未知 id 404、重复删/恢复幂等。
#[tokio::test]
async fn 控制台笔记全生命周期与冲突合并() {
    let edge = start_edge().await;
    let client = http_client();

    // 未登录 → 401。
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        "/console/api/notes",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = console_session(&client, &edge).await;

    // 新建：服务端分配 id，rev=1。
    let (status, _, body) = json_post(
        &client,
        &edge,
        "/console/api/notes",
        Some(&session),
        serde_json::json!({"title": "采购清单", "tags": ["生活"], "body": "牛奶"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let created: serde_json::Value = serde_json::from_slice(&body).expect("新建响应");
    let id = created["id"].as_str().expect("id").to_owned();
    assert!(id.starts_with("note-"), "服务端分配 id：{id}");
    assert_eq!(created["rev"], 1);

    // 列表：tags 是数组、带 updatedAt/deleted，不带正文。
    let (status, _, body) =
        request_with_session(&client, &edge, "GET", "/console/api/notes", &session, None).await;
    assert_eq!(status, StatusCode::OK);
    let list: serde_json::Value = serde_json::from_slice(&body).expect("列表响应");
    let notes = list["notes"].as_array().expect("notes 数组");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["id"], id.as_str());
    assert_eq!(notes[0]["tags"], serde_json::json!(["生活"]));
    assert_eq!(notes[0]["deleted"], false);
    assert!(notes[0]["updatedAt"].as_i64().is_some());
    assert!(notes[0].get("content").is_none(), "列表不带正文");

    // 单篇含正文。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/notes/{id}"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let note: serde_json::Value = serde_json::from_slice(&body).expect("单篇响应");
    assert_eq!(note["content"], "牛奶");
    assert_eq!(note["rev"], 1);
    assert_eq!(note["tags"], serde_json::json!(["生活"]));

    // CAS 更新命中（expectedRevision=1 → rev=2）。
    let put = |rev: i64, title: &str, body_text: &str| {
        serde_json::json!({
            "expectedRevision": rev, "title": title,
            "tags": ["生活", "清单"], "body": body_text,
        })
        .to_string()
        .into_bytes()
    };
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "PUT",
        &format!("/console/api/notes/{id}"),
        &session,
        Some(put(1, "采购清单 v2", "牛奶 面包")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated: serde_json::Value = serde_json::from_slice(&body).expect("更新响应");
    assert_eq!(updated["rev"], 2);

    // 过期 expectedRevision → 409 + 服务端当前版本全文（供合并 UI 左右对照）。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "PUT",
        &format!("/console/api/notes/{id}"),
        &session,
        Some(put(1, "本地草稿", "本地改的正文")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let conflict: serde_json::Value = serde_json::from_slice(&body).expect("冲突响应");
    assert_eq!(conflict["error"], "conflict");
    assert_eq!(conflict["current"]["rev"], 2);
    assert_eq!(conflict["current"]["content"], "牛奶 面包");
    assert_eq!(conflict["current"]["title"], "采购清单 v2");
    assert_eq!(
        conflict["current"]["tags"],
        serde_json::json!(["生活", "清单"])
    );

    // 拿冲突返回的当前 rev 重试 → 命中（合并后提交路径）。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "PUT",
        &format!("/console/api/notes/{id}"),
        &session,
        Some(put(2, "采购清单 v3", "牛奶 面包 鸡蛋")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let merged: serde_json::Value = serde_json::from_slice(&body).expect("合并提交响应");
    assert_eq!(merged["rev"], 3);

    // 搜索：q 搜正文（中文 percent-encoded，Query 提取器解码）。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?q=%E9%9D%A2%E5%8C%85",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hits: serde_json::Value = serde_json::from_slice(&body).expect("搜索响应");
    assert_eq!(hits["notes"].as_array().expect("数组").len(), 1);
    // 无命中。
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?q=%E4%B8%8D%E5%AD%98%E5%9C%A8%E7%9A%84%E8%AF%8D",
        &session,
        None,
    )
    .await;
    let misses: serde_json::Value = serde_json::from_slice(&body).expect("搜索响应");
    assert!(misses["notes"].as_array().expect("数组").is_empty());
    // tag 精确：「清单」命中，子串「清」不命中。
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?tag=%E6%B8%85%E5%8D%95",
        &session,
        None,
    )
    .await;
    let tagged: serde_json::Value = serde_json::from_slice(&body).expect("标签响应");
    assert_eq!(tagged["notes"].as_array().expect("数组").len(), 1);
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?tag=%E6%B8%85",
        &session,
        None,
    )
    .await;
    let partial: serde_json::Value = serde_json::from_slice(&body).expect("标签响应");
    assert!(partial["notes"].as_array().expect("数组").is_empty());

    // 软删 → 墓碑：默认列表不见，includeDeleted 可见。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "DELETE",
        &format!("/console/api/notes/{id}"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let deleted: serde_json::Value = serde_json::from_slice(&body).expect("删除响应");
    assert_eq!(deleted["ok"], true);
    assert_eq!(deleted["rev"], 4);
    let (_, _, body) =
        request_with_session(&client, &edge, "GET", "/console/api/notes", &session, None).await;
    let list: serde_json::Value = serde_json::from_slice(&body).expect("列表响应");
    assert!(list["notes"].as_array().expect("数组").is_empty());
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?includeDeleted=1",
        &session,
        None,
    )
    .await;
    let trash: serde_json::Value = serde_json::from_slice(&body).expect("回收站响应");
    let items = trash["notes"].as_array().expect("数组");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["deleted"], true);
    // 墓碑单篇仍带正文（行内保留，供恢复）。
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/notes/{id}"),
        &session,
        None,
    )
    .await;
    let tomb: serde_json::Value = serde_json::from_slice(&body).expect("墓碑单篇响应");
    assert_eq!(tomb["deleted"], true);
    assert_eq!(tomb["content"], "牛奶 面包 鸡蛋");
    // 重复删除幂等。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "DELETE",
        &format!("/console/api/notes/{id}"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let again: serde_json::Value = serde_json::from_slice(&body).expect("幂等删除响应");
    assert_eq!(again["rev"], 4);

    // 恢复：正文带回，rev+1；重复恢复幂等。
    let (status, _, body) = json_post(
        &client,
        &edge,
        &format!("/console/api/notes/{id}/restore"),
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let restored: serde_json::Value = serde_json::from_slice(&body).expect("恢复响应");
    assert_eq!(restored["rev"], 5);
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/notes/{id}"),
        &session,
        None,
    )
    .await;
    let back: serde_json::Value = serde_json::from_slice(&body).expect("恢复后单篇");
    assert_eq!(back["deleted"], false);
    assert_eq!(back["content"], "牛奶 面包 鸡蛋");
    let (status, _, _) = json_post(
        &client,
        &edge,
        &format!("/console/api/notes/{id}/restore"),
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "未删恢复幂等");

    // 未知 id → 404（读/写/删/恢复一致）。
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes/no-such",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "PUT",
        "/console/api/notes/no-such",
        &session,
        Some(put(0, "x", "x")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "DELETE",
        "/console/api/notes/no-such",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/notes/no-such/restore",
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 审计：note.* 事件齐全，detail.via=console。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/audit?type=note",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit: serde_json::Value = serde_json::from_slice(&body).expect("审计响应");
    let events = audit["events"].as_array().expect("事件数组");
    let names: Vec<&str> = events
        .iter()
        .filter_map(|event| event["event"].as_str())
        .collect();
    for expected in ["note.create", "note.update", "note.delete", "note.restore"] {
        assert!(names.contains(&expected), "审计缺 {expected}：{names:?}");
    }
    assert!(
        events
            .iter()
            .all(|event| event["detail"]["via"] == "console"),
        "note.* 审计必须带 via=console"
    );
}

/// console 图片上传：魔数校验（拒 SVG/文本/空）→ sha256 去重 → 会话鉴权渲染；
/// 未登录 401、坏 sha 400、未知 sha 404；审计 note.blob。
#[tokio::test]
async fn 控制台图片上传去重与会话渲染() {
    let edge = start_edge().await;
    let client = http_client();
    let png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
    // 独立口径（Python hashlib）算出的已知答案，交叉验证服务端 sha256。
    const PNG_SHA: &str = "7f47b756761a46e6d4a4d96f0d8a4448f8449235009d1f3ad1493f5c773c19e8";

    // 未登录上传 → 401。
    let (status, _, _) = request(
        &client,
        &edge,
        "POST",
        "/console/api/blobs",
        None,
        None,
        Some(png.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = console_session(&client, &edge).await;

    // 上传 → sha256/size/mime/url。
    let (status, _, body) =
        raw_upload(&client, &edge, "/console/api/blobs", &session, png.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let up: serde_json::Value = serde_json::from_slice(&body).expect("上传响应");
    assert_eq!(up["sha256"], PNG_SHA);
    assert_eq!(up["size"], png.len());
    assert_eq!(up["mime"], "image/png");
    assert_eq!(up["url"], format!("/console/api/blobs/{PNG_SHA}"));

    // 去重：同内容再传返回同 sha（库里只有一份）。
    let (status, _, body) =
        raw_upload(&client, &edge, "/console/api/blobs", &session, png.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let again: serde_json::Value = serde_json::from_slice(&body).expect("重复上传响应");
    assert_eq!(again["sha256"], PNG_SHA);
    assert_eq!(
        edge.db
            .blob_get(PNG_SHA)
            .expect("读 blob")
            .expect("存在")
            .len(),
        png.len()
    );

    // 会话渲染：字节一致 + mime + 内容寻址长缓存 + nosniff。
    let (status, headers, body) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/blobs/{PNG_SHA}"),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), png.as_slice());
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert!(headers
        .get(header::CACHE_CONTROL)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");

    // 未登录读 → 401（console 渲染不能借用设备凭据端点）。
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        &format!("/console/api/blobs/{PNG_SHA}"),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // 坏 sha → 400；未知 sha → 404。
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/blobs/not-a-sha",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/blobs/{}", "0".repeat(64)),
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // SVG（XSS 载体）/纯文本/空文件 → 400。
    for bad in [
        b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>".to_vec(),
        b"plain text".to_vec(),
        Vec::new(),
    ] {
        let (status, _, _) = raw_upload(&client, &edge, "/console/api/blobs", &session, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // 审计 note.blob（via=console）。
    let rows = edge
        .db
        .audit_query(Some("note.blob"), None, None, None, None, 10);
    assert_eq!(
        rows.len(),
        2,
        "两次上传各留一条审计（去重是存储层，审计留痕）"
    );
    let detail: serde_json::Value =
        serde_json::from_str(&rows[0].detail_json).expect("审计 detail");
    assert_eq!(detail["via"], "console");
    assert_eq!(detail["sha256"], PNG_SHA);
}

/// B1 tags 契约：sync changes 下发一律 JSON 数组（含旧双重编码存储的归一），
/// PC remote_tags 数组/字符串双兼容不破坏；console 与 sync 读同一权威形态。
#[tokio::test]
async fn 同步增量tags统一下发数组() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("测试设备", None).expect("预置设备");

    // 设备走 sync PUT 写笔记（tags 数组）。Json 提取器要 content-type，
    // 公共 request() 不带（它主要服务无体/设备凭据用例），这里自建。
    let builder = Request::builder()
        .method("PUT")
        .uri(format!("http://{}/api/notes/n-tags", edge.addr))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("qx_token={token}"));
    let response = client
        .request(
            builder
                .body(axum::body::Body::from(
                    serde_json::json!({"baseRev": 0, "title": "标签契约", "tags": ["甲", "乙"], "body": "v1"})
                        .to_string(),
                ))
                .expect("请求合法"),
        )
        .await
        .expect("请求成功");
    assert_eq!(response.status(), StatusCode::OK);

    // 旧存储形态：双重编码字符串直接入 db（历史数据模拟）。
    edge.db
        .note_put(
            "n-legacy",
            0,
            "旧笔记",
            "\"[\\\"旧标签\\\"]\"",
            "",
            false,
            b"legacy",
            false,
            None,
            "dev-legacy",
        )
        .expect("旧形态写入");

    // sync changes：两条 notes 的 tags 都是 JSON 数组。
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/api/sync/changes?cursor=0",
        Some(&token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&body).expect("增量响应");
    let changes = page["changes"].as_array().expect("changes 数组");
    assert_eq!(changes.len(), 2);
    for change in changes {
        assert!(
            change["tags"].is_array(),
            "tags 必须是数组（B1 契约）：{}",
            change["tags"]
        );
    }
    let fresh = changes
        .iter()
        .find(|c| c["id"] == "n-tags")
        .expect("新笔记");
    assert_eq!(fresh["tags"], serde_json::json!(["甲", "乙"]));
    let legacy = changes
        .iter()
        .find(|c| c["id"] == "n-legacy")
        .expect("旧笔记");
    assert_eq!(
        legacy["tags"],
        serde_json::json!(["旧标签"]),
        "双重编码归一"
    );

    // console 读同一权威形态（列表与单篇 tags 都是数组）。
    let session = console_session(&client, &edge).await;
    let (_, _, body) =
        request_with_session(&client, &edge, "GET", "/console/api/notes", &session, None).await;
    let list: serde_json::Value = serde_json::from_slice(&body).expect("列表响应");
    for note in list["notes"].as_array().expect("数组") {
        assert!(note["tags"].is_array(), "console 列表 tags 也是数组");
    }
}

// ---- B4：文件夹/置顶/版本快照/硬删/设备面 blob（docs/34 §1.3 完整笔记）----

/// 设备面 JSON 请求帮手（Json 提取器要 content-type，公共 request() 不带）。
async fn device_json(
    client: &HttpClient,
    edge: &Edge,
    method: &str,
    path: &str,
    token: &str,
    payload: Option<serde_json::Value>,
) -> (StatusCode, Bytes) {
    let builder = Request::builder()
        .method(method)
        .uri(format!("http://{}{path}", edge.addr))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("qx_token={token}"));
    let body = payload
        .map(|v| axum::body::Body::from(v.to_string()))
        .unwrap_or_default();
    let response = client
        .request(builder.body(body).expect("请求合法"))
        .await
        .expect("请求成功");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读体")
        .to_bytes();
    (status, bytes)
}

/// 设备面笔记列表/单篇：folder 前缀过滤（含子文件夹）、pinned 优先排序、
/// folder/pinned 字段透传；console 列表同口径；文件夹移动=改 folder 正常 PUT。
#[tokio::test]
async fn 设备面笔记列表过滤排序与字段透传() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("测试设备", None).expect("预置设备");

    for (id, folder, pinned, mtime) in [
        ("n-a", "工作/项目", true, 1000_i64),
        ("n-b", "工作", false, 2000),
        ("n-c", "", true, 500),
    ] {
        let (status, _) = device_json(
            &client,
            &edge,
            "PUT",
            &format!("/api/notes/{id}"),
            &token,
            Some(serde_json::json!({
                "baseRev": 0, "title": id, "tags": ["工作"],
                "folder": folder, "pinned": pinned, "body": "v1", "mtimeMs": mtime
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id} 创建");
    }

    // 全量列表：pinned 优先（n-a mtime1000 > n-c mtime500），再 mtime 降序。
    let (status, body) = device_json(&client, &edge, "GET", "/api/notes", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&body).expect("列表响应");
    let ids: Vec<&str> = page["notes"]
        .as_array()
        .expect("notes 数组")
        .iter()
        .map(|n| n["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["n-a", "n-c", "n-b"], "pinned desc, mtime desc");
    let folders = page["folders"].as_array().expect("folders 数组");
    assert!(folders.iter().any(|f| f == "工作"));
    assert!(folders.iter().any(|f| f == "工作/项目"));
    let first = &page["notes"][0];
    assert_eq!(first["folder"], "工作/项目");
    assert_eq!(first["pinned"], true);

    // folder 前缀过滤含子文件夹；尾斜杠归一。
    let (_, body) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes?folder=工作/",
        &token,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("过滤响应");
    let ids: Vec<&str> = page["notes"]
        .as_array()
        .expect("数组")
        .iter()
        .map(|n| n["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["n-a", "n-b"], "工作 前缀含 工作/项目");

    // 单篇全文：folder/pinned/content 齐备；未知 id 404。
    let (status, body) = device_json(&client, &edge, "GET", "/api/notes/n-a", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let note: serde_json::Value = serde_json::from_slice(&body).expect("单篇");
    assert_eq!(note["folder"], "工作/项目");
    assert_eq!(note["pinned"], true);
    assert_eq!(note["content"], "v1");
    let (status, _) = device_json(&client, &edge, "GET", "/api/notes/nope", &token, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 增量下发带 folder/pinned/purged（契约1）。
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        "/api/sync/changes?cursor=0",
        Some(&token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&body).expect("增量响应");
    let change = page["changes"]
        .as_array()
        .expect("数组")
        .iter()
        .find(|c| c["id"] == "n-a")
        .expect("n-a 条目");
    assert_eq!(change["folder"], "工作/项目");
    assert_eq!(change["pinned"], true);
    assert_eq!(change["purged"], false);

    // console 列表同口径；文件夹移动=改 folder 字段正常 PUT（契约7，无专用端点）。
    let session = console_session(&client, &edge).await;
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?folder=工作/项目",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&body).expect("console 列表");
    assert_eq!(page["notes"].as_array().expect("数组").len(), 1);
    assert_eq!(page["notes"][0]["folder"], "工作/项目");
    assert_eq!(page["notes"][0]["pinned"], true);
    assert!(page["folders"].as_array().expect("folders").len() >= 2);

    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "PUT",
        "/console/api/notes/n-b",
        &session,
        Some(
            serde_json::json!({
                "title": "n-b", "tags": ["工作"], "folder": "工作/归档",
                "pinned": false, "body": "v1", "expectedRevision": 1
            })
            .to_string()
            .into_bytes(),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "移动=正常 PUT：{}",
        String::from_utf8_lossy(&body)
    );
    let moved: serde_json::Value = serde_json::from_slice(&body).expect("put 响应");
    assert_eq!(moved["rev"], 2);
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes?folder=工作",
        &session,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("过滤响应");
    assert_eq!(
        page["notes"].as_array().expect("数组").len(),
        2,
        "子文件夹仍在前缀内"
    );
}

/// 版本快照双面：列表 rev 降序无正文、单版全文对照、restore=新一次 put（rev+1）、
/// baseRev/expectedRevision CAS 409 语义各面同既有 note_put、墓碑可经版本恢复。
#[tokio::test]
async fn 版本快照与恢复cas双面() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("测试设备", None).expect("预置设备");

    for (rev, title, folder, body) in [
        (0, "v1", "工作", "first"),
        (1, "v2", "工作/子", "second"),
        (2, "v3", "工作/子", "third"),
    ] {
        let (status, _) = device_json(
            &client,
            &edge,
            "PUT",
            "/api/notes/n-v",
            &token,
            Some(serde_json::json!({
                "baseRev": rev, "title": title, "tags": ["甲"],
                "folder": folder, "pinned": true, "body": body
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // 设备面版本列表：rev 降序、无 content/pinned 字段、createdAt 为秒级数字。
    let (status, body) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes/n-v/versions",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&body).expect("版本列表");
    let versions = page["versions"].as_array().expect("versions 数组");
    assert_eq!(versions.len(), 2, "3 次写产生 rev1/rev2 两个快照");
    assert_eq!(versions[0]["rev"], 2);
    assert_eq!(versions[1]["rev"], 1);
    assert!(versions[0].get("content").is_none());
    assert!(versions[0].get("pinned").is_none());
    assert!(versions[0]["createdAt"].is_number());
    assert_eq!(versions[1]["folder"], "工作");
    assert_eq!(versions[0]["folder"], "工作/子");

    // 单版全文（对照用）；未知版本 404、非法 rev 400、未知笔记 404。
    let (status, body) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes/n-v/versions/1",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ver: serde_json::Value = serde_json::from_slice(&body).expect("单版");
    assert_eq!(ver["content"], "first");
    assert_eq!(ver["title"], "v1");
    let (status, _) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes/n-v/versions/99",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes/n-v/versions/abc",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes/nope/versions",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // restore rev1：CAS baseRev=3 命中 → 新 rev4，内容/标题/folder 回到 v1，pinned 保留。
    let (status, body) = device_json(
        &client,
        &edge,
        "POST",
        "/api/notes/n-v/versions/1/restore",
        &token,
        Some(serde_json::json!({ "baseRev": 3 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let applied: serde_json::Value = serde_json::from_slice(&body).expect("restore 响应");
    assert_eq!(applied["rev"], 4);
    assert!(applied["updatedAt"].is_number());
    let (_, body) = device_json(&client, &edge, "GET", "/api/notes/n-v", &token, None).await;
    let note: serde_json::Value = serde_json::from_slice(&body).expect("单篇");
    assert_eq!(note["content"], "first");
    assert_eq!(note["title"], "v1");
    assert_eq!(note["folder"], "工作");
    assert_eq!(note["pinned"], true);

    // 过期 baseRev → 409，设备面形状同 note_put（current 无全文）。
    let (status, body) = device_json(
        &client,
        &edge,
        "POST",
        "/api/notes/n-v/versions/1/restore",
        &token,
        Some(serde_json::json!({ "baseRev": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let conflict: serde_json::Value = serde_json::from_slice(&body).expect("409");
    assert_eq!(conflict["error"], "conflict");
    assert_eq!(conflict["current"]["rev"], 4);
    assert!(conflict["current"].get("content").is_none());

    // 空体 restore（省略 baseRev）→ 不做预检，直接 rev5。
    let (status, body) = device_json(
        &client,
        &edge,
        "POST",
        "/api/notes/n-v/versions/2/restore",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let applied: serde_json::Value = serde_json::from_slice(&body).expect("restore 响应");
    assert_eq!(applied["rev"], 5);

    // restore 进 change_log（purged=false）。
    let (_, _, body) = request(
        &client,
        &edge,
        "GET",
        "/api/sync/changes?cursor=0",
        Some(&token),
        None,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("增量");
    let last = page["changes"]
        .as_array()
        .expect("数组")
        .iter()
        .filter(|c| c["id"] == "n-v")
        .next_back()
        .expect("n-v 条目");
    assert_eq!(last["rev"], 5);
    assert_eq!(last["content"], "second");
    assert_eq!(last["purged"], false);

    // console 面：列表/单版/restore + expectedRevision CAS（409 带全文）+ 审计。
    let session = console_session(&client, &edge).await;
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes/n-v/versions",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&body).expect("console 版本列表");
    let revs: Vec<i64> = page["versions"]
        .as_array()
        .expect("数组")
        .iter()
        .map(|v| v["rev"].as_i64().expect("rev"))
        .collect();
    assert_eq!(revs, [4, 3, 2, 1], "restore 也产生快照");
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes/n-v/versions/3",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ver: serde_json::Value = serde_json::from_slice(&body).expect("单版");
    assert_eq!(ver["content"], "third");

    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "POST",
        "/console/api/notes/n-v/versions/3/restore",
        &session,
        Some(
            serde_json::json!({ "expectedRevision": 5 })
                .to_string()
                .into_bytes(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let applied: serde_json::Value = serde_json::from_slice(&body).expect("restore 响应");
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["rev"], 6);

    // 过期 expectedRevision → 409 附服务端全文（走既有合并 UI）。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "POST",
        "/console/api/notes/n-v/versions/1/restore",
        &session,
        Some(
            serde_json::json!({ "expectedRevision": 1 })
                .to_string()
                .into_bytes(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let conflict: serde_json::Value = serde_json::from_slice(&body).expect("409");
    assert_eq!(conflict["current"]["rev"], 6);
    assert_eq!(conflict["current"]["content"], "third");

    // 软删成墓碑后仍可经版本恢复（deleted=false 复活）。
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "DELETE",
        "/console/api/notes/n-v",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "POST",
        "/console/api/notes/n-v/versions/3/restore",
        &session,
        Some(serde_json::json!({}).to_string().into_bytes()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/notes/n-v",
        &session,
        None,
    )
    .await;
    let note: serde_json::Value = serde_json::from_slice(&body).expect("单篇");
    assert_eq!(note["deleted"], false);
    assert_eq!(note["content"], "third");
    assert_eq!(note["rev"], 8);

    let rows = edge
        .db
        .audit_query(Some("note.version_restore"), None, None, None, None, 10);
    assert!(!rows.is_empty(), "console 版本恢复审计");
    assert!(rows
        .iter()
        .any(|r| r.detail_json.contains("\"via\":\"console\"")));
    let rows = edge.db.audit_query(
        Some("sync.note_version_restore"),
        None,
        None,
        None,
        None,
        10,
    );
    assert!(!rows.is_empty(), "设备面版本恢复审计");
}

/// 硬删双面：真删 notes+versions、孤儿 blob 清理（共享引用保留）、change_log
/// purged 墓碑传播（硬删 true / 软删 false）、404 幂等、审计。
#[tokio::test]
async fn 硬删双面与purged墓碑传播() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("测试设备", None).expect("预置设备");
    let sha_keep = qx_server::crypto::sha256_hex(b"keepme");
    let sha_keep2 = qx_server::crypto::sha256_hex(b"keepme2");

    // n-h1 两版（rev1 正文与 n-h2 共享 sha_keep）；n-h2 单版。
    for (id, base, body) in [
        ("n-h1", 0, "keepme"),
        ("n-h1", 1, "keepme2"),
        ("n-h2", 0, "keepme"),
    ] {
        let (status, _) = device_json(
            &client,
            &edge,
            "PUT",
            &format!("/api/notes/{id}"),
            &token,
            Some(serde_json::json!({ "baseRev": base, "title": id, "tags": [], "body": body })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // 设备面软删（默认无 hard）：墓碑 rev3，purged=false 且保留 title。
    let (status, body) =
        device_json(&client, &edge, "DELETE", "/api/notes/n-h1", &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let soft: serde_json::Value = serde_json::from_slice(&body).expect("软删响应");
    assert_eq!(soft["ok"], true);
    assert_eq!(soft["rev"], 3);
    let (_, _, body) = request(
        &client,
        &edge,
        "GET",
        "/api/sync/changes?cursor=0",
        Some(&token),
        None,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("增量");
    let soft_change = page["changes"]
        .as_array()
        .expect("数组")
        .iter()
        .filter(|c| c["id"] == "n-h1")
        .next_back()
        .expect("软删条目");
    assert_eq!(soft_change["deleted"], true);
    assert_eq!(soft_change["purged"], false, "软删墓碑不带 purged");
    assert_eq!(soft_change["title"], "n-h1");
    let cursor = page["cursor"].as_i64().expect("cursor");

    // 设备面硬删：真删行+快照；孤儿 sha_keep2 清理，共享 sha_keep 保留（n-h2 引用）。
    let (status, body) = device_json(
        &client,
        &edge,
        "DELETE",
        "/api/notes/n-h1?hard=1",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).expect("硬删响应")["ok"],
        true
    );
    let (status, _) = device_json(&client, &edge, "GET", "/api/notes/n-h1", &token, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = device_json(
        &client,
        &edge,
        "GET",
        "/api/notes/n-h1/versions",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        &format!("/api/sync/blobs/{sha_keep2}"),
        Some(&token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "孤儿 blob 已清理");
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        &format!("/api/sync/blobs/{sha_keep}"),
        Some(&token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "共享 blob 保留");

    // 硬删墓碑下发：purged=true、rev 续增、无正文；全量重拉同样 purged。
    let (_, _, body) = request(
        &client,
        &edge,
        "GET",
        &format!("/api/sync/changes?cursor={cursor}"),
        Some(&token),
        None,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("增量");
    let tomb = page["changes"]
        .as_array()
        .expect("数组")
        .iter()
        .find(|c| c["id"] == "n-h1")
        .expect("硬删墓碑");
    assert_eq!(tomb["purged"], true);
    assert_eq!(tomb["deleted"], true);
    assert_eq!(tomb["rev"], 4);
    assert_eq!(tomb["content"], serde_json::Value::Null);
    assert_eq!(tomb["title"], "");

    // console 面硬删 n-h2：共享 sha_keep 失去最后引用 → 清理；审计双面齐备。
    let session = console_session(&client, &edge).await;
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "DELETE",
        "/console/api/notes/n-h2?hard=1",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        &format!("/api/sync/blobs/{sha_keep}"),
        Some(&token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "最后引用消失后清理");

    // 未知 id 硬删双面 404（客户端按已删幂等处理）。
    let (status, _) = device_json(
        &client,
        &edge,
        "DELETE",
        "/api/notes/ghost?hard=1",
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "DELETE",
        "/console/api/notes/ghost?hard=1",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 全量重拉：硬删后行不存在，该 id 的历史软删墓碑条目也合成 purged=true
    // （n-h1 软 rev3 + 硬 rev4、n-h2 硬 rev2，共 3 条）；客户端按幂等真删处理。
    let (_, _, body) = request(
        &client,
        &edge,
        "GET",
        "/api/sync/changes?cursor=0",
        Some(&token),
        None,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("增量");
    let tombs: Vec<&serde_json::Value> = page["changes"]
        .as_array()
        .expect("数组")
        .iter()
        .filter(|c| c["purged"] == true)
        .collect();
    assert_eq!(tombs.len(), 3, "n-h1 软+硬两条、n-h2 硬一条，均 purged");
    assert_eq!(tombs.iter().filter(|c| c["id"] == "n-h1").count(), 2);
    assert_eq!(tombs.iter().filter(|c| c["id"] == "n-h2").count(), 1);
    assert!(tombs.iter().all(|c| c["content"].is_null()));
    assert!(page["changes"]
        .as_array()
        .expect("数组")
        .iter()
        .filter(|c| c["id"] == "n-h1" || c["id"] == "n-h2")
        .all(|c| c["deleted"] == true));

    let rows = edge
        .db
        .audit_query(Some("sync.note_hard_delete"), None, None, None, None, 10);
    assert!(!rows.is_empty(), "设备面硬删审计");
    let rows = edge
        .db
        .audit_query(Some("note.hard_delete"), None, None, None, None, 10);
    assert!(!rows.is_empty(), "console 硬删审计");
    assert!(rows
        .iter()
        .any(|r| r.detail_json.contains("\"via\":\"console\"")));
}

/// 设备面 blob 通道（复用 /api/sync/blobs/{sha}）：sha 一致性、去重幂等、
/// ?image=1 魔数门槛（拒 SVG/文本）、不带旗标通用通道（大字节日照旧）。
#[tokio::test]
async fn 设备blob图片旗标与sha校验() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("测试设备", None).expect("预置设备");
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
    let png_sha = qx_server::crypto::sha256_hex(&png);

    // ?image=1 收 PNG；重复上传幂等（sha256 去重）；下载字节一致。
    let (status, _, _) = request(
        &client,
        &edge,
        "PUT",
        &format!("/api/sync/blobs/{png_sha}?image=1"),
        Some(&token),
        None,
        Some(png.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = request(
        &client,
        &edge,
        "PUT",
        &format!("/api/sync/blobs/{png_sha}?image=1"),
        Some(&token),
        None,
        Some(png.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "同 hash 幂等");
    let (status, _, body) = request(
        &client,
        &edge,
        "GET",
        &format!("/api/sync/blobs/{png_sha}"),
        Some(&token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), png.as_slice());

    // ?image=1 拒 SVG 与纯文本（魔数门槛，防 XSS）。
    for bad in [b"<svg onload=alert(1)>".to_vec(), b"plain text".to_vec()] {
        let sha = qx_server::crypto::sha256_hex(&bad);
        let (status, _, _) = request(
            &client,
            &edge,
            "PUT",
            &format!("/api/sync/blobs/{sha}?image=1"),
            Some(&token),
            None,
            Some(bad),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "image=1 必须拒非图片");
    }

    // 不带旗标：通用通道（>256KiB 笔记正文/技能差量包）不受魔数门槛影响。
    let big = vec![b'x'; 300 * 1024];
    let big_sha = qx_server::crypto::sha256_hex(&big);
    let (status, _, _) = request(
        &client,
        &edge,
        "PUT",
        &format!("/api/sync/blobs/{big_sha}"),
        Some(&token),
        None,
        Some(big),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "通用通道大字节日照旧");

    // sha 与内容不符 → 400；未鉴权 → 401。
    let (status, _, _) = request(
        &client,
        &edge,
        "PUT",
        &format!("/api/sync/blobs/{png_sha}"),
        Some(&token),
        None,
        Some(b"other bytes".to_vec()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = request(
        &client,
        &edge,
        "PUT",
        &format!("/api/sync/blobs/{png_sha}?image=1"),
        None,
        None,
        Some(png),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---- B3 任务1：版本戳 ----

/// /healthz 无鉴权带版本戳：`ok` 或 `ok <commit>`（部署验收唯一判据）。
#[tokio::test]
async fn healthz无鉴权带版本戳() {
    let edge = start_edge().await;
    let client = http_client();
    let (status, _, body) = request(&client, &edge, "GET", "/healthz", None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8(body.to_vec()).expect("utf8");
    assert!(
        text == "ok" || text.starts_with("ok "),
        "healthz 形态必须是 ok / ok <commit>：{text}"
    );
}

// ---- B3 任务2：限流多键（HTTP 层；client_ip 信任链单测在 web.rs）----

/// 带 XFF 的 JSON POST（测试对端是回环，XFF 被采信——正好模拟反代后的真实客户端）。
async fn json_post_xff(
    client: &HttpClient,
    edge: &Edge,
    path: &str,
    xff: &str,
    payload: serde_json::Value,
) -> (StatusCode, HeaderMap, Bytes) {
    let builder = Request::builder()
        .method("POST")
        .uri(format!("http://{}{path}", edge.addr))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", xff);
    let response = client
        .request(
            builder
                .body(axum::body::Body::from(payload.to_string()))
                .expect("请求合法"),
        )
        .await
        .expect("请求成功");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("读体")
        .to_bytes();
    (status, headers, bytes)
}

/// 配对三键：ip 桶锁了换 IP 也没用（码指纹桶跟着锁）；换新码新 IP 不受牵连。
#[tokio::test]
async fn 配对限流三键跨ip锁码() {
    let edge = start_edge().await;
    let client = http_client();
    let bad = serde_json::json!({"code": "AAAAAAAAAAAA"});
    // 同一伪造码从同一 IP 失败 5 次 → 第 6 次 429。
    for _ in 0..5 {
        let (status, _, _) =
            json_post_xff(&client, &edge, "/api/pair/submit", "192.0.2.1", bad.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _, _) =
        json_post_xff(&client, &edge, "/api/pair/submit", "192.0.2.1", bad.clone()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "ip 桶第 6 次锁");
    // 换 IP 撞同一码：码指纹桶已锁 → 依旧 429（分布式撞码被挡）。
    let (status, _, _) =
        json_post_xff(&client, &edge, "/api/pair/submit", "192.0.2.2", bad.clone()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "码桶跨 IP 锁");
    // 新码 + 新 IP：两桶都干净 → 正常走到兑换（码无效 403，不是 429）。
    let (status, _, _) = json_post_xff(
        &client,
        &edge,
        "/api/pair/submit",
        "192.0.2.3",
        serde_json::json!({"code": "BBBBBBBBBBBB"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// 登录双桶：ip 紧（5 次）、用户名宽（20 次）——NAT 后不同 IP 同用户名不误伤。
#[tokio::test]
async fn 登录用户名宽桶二十次才锁() {
    let edge = start_edge().await;
    edge.db.add_user("admin", "pass-123456").expect("预置用户");
    let client = http_client();
    let wrong = serde_json::json!({"username": "admin", "password": "wrong-pass"});
    // 20 个不同 IP 各失败一次：ip 桶都没满，用户名桶 20 次才锁 → 前 20 次都是 401。
    for index in 1..=20 {
        let (status, _, _) = json_post_xff(
            &client,
            &edge,
            "/console/api/login",
            &format!("192.0.2.{index}"),
            wrong.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "第 {index} 次不应被锁");
    }
    // 第 21 次：用户名桶已锁。
    let (status, _, _) = json_post_xff(
        &client,
        &edge,
        "/console/api/login",
        "192.0.2.99",
        wrong.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // 别的用户名不受牵连。
    let (status, _, _) = json_post_xff(
        &client,
        &edge,
        "/console/api/login",
        "192.0.2.100",
        serde_json::json!({"username": "other", "password": "wrong-pass"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---- B3 任务3：KV 白名单 + 只读浏览 ----

/// 设备 sync 写 KV：白名单外 403（fail-closed）；console 只读列表/查看不泄露白名单外条目。
#[tokio::test]
async fn kv白名单写拦截与console只读() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("测试设备", None).expect("预置设备");

    let put = |ns: &'static str, key: &'static str| {
        let token = token.clone();
        // 借用而非 move：闭包要反复调用，client/edge 后面还要用。
        let client = &client;
        let edge = &edge;
        async move {
            let builder = Request::builder()
                .method("PUT")
                .uri(format!("http://{}/api/kv/{ns}/{key}", edge.addr))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, format!("qx_token={token}"));
            let response = client
                .request(
                    builder
                        .body(axum::body::Body::from(
                            serde_json::json!({"baseRev": 0, "value": {"theme": "dark"}})
                                .to_string(),
                        ))
                        .expect("请求合法"),
                )
                .await
                .expect("请求成功");
            response.status()
        }
    };
    assert_eq!(put("evil.ns", "k").await, StatusCode::FORBIDDEN);
    assert_eq!(put("dsh.profile..config", "k").await, StatusCode::FORBIDDEN);
    assert_eq!(put("qianxun.settings", "theme").await, StatusCode::OK);
    assert_eq!(
        put("dsh.profile.default.config", "ui").await,
        StatusCode::OK
    );
    // 实测实现两族（PC sync 认领 dsh-home/skills）必须放行，否则线上同步被拒收。
    assert_eq!(put("skills", "manifest").await, StatusCode::OK);
    assert_eq!(put("dsh-home", "AGENTS.md").await, StatusCode::OK);

    let session = console_session(&client, &edge).await;
    let (status, _, body) =
        request_with_session(&client, &edge, "GET", "/console/api/kv", &session, None).await;
    assert_eq!(status, StatusCode::OK);
    let list: serde_json::Value = serde_json::from_slice(&body).expect("kv 列表");
    let entries = list["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 4, "白名单外条目不可见");
    // 只读查看：值本体回 JSON；白名单外/不存在一律 404。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/kv/qianxun.settings/theme",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entry: serde_json::Value = serde_json::from_slice(&body).expect("kv 条目");
    assert_eq!(entry["value"]["theme"], "dark");
    assert_eq!(entry["rev"], 1);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/kv/evil.ns/k",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // 未登录 → 401。
    let (status, _, _) = request(&client, &edge, "GET", "/console/api/kv", None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---- B3 任务4：实例 token TTL ----

/// 过期即拒（sync Bearer + WS hello 双路）；console 轮换可设 TTL，旧 token 立即失效。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 实例token过期拒与console轮换() {
    let edge = start_edge().await;
    let client = http_client();
    let token = register_instance(&edge.db, "i-ttl", "主机TTL").await;

    // 设一个已过期的 TTL（负秒 → 落在过去）。
    edge.db
        .rotate_instance_token("i-ttl", Some(-5))
        .expect("设过期");
    // sync Bearer 路：401。
    let builder = Request::builder()
        .method("GET")
        .uri(format!("http://{}/api/sync/changes?cursor=0", edge.addr))
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let response = client
        .request(builder.body(axum::body::Body::empty()).expect("请求合法"))
        .await
        .expect("请求成功");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // WS hello 路：token_expired（可行动错误码，不是 bad_token）。
    let channels = transport::connect(&format!("ws://{}/qx-ws", edge.addr))
        .await
        .expect("连边缘");
    let TunnelChannels {
        ctrl_tx,
        mut ctrl_rx,
        ..
    } = channels;
    ctrl_tx
        .send(Frame::Hello {
            role: Role::Instance,
            instance_id: Some("i-ttl".into()),
            instance_token: Some(token.clone()),
            device_token: None,
            meta: None,
        })
        .await
        .expect("发 hello");
    match tokio::time::timeout(Duration::from_secs(5), ctrl_rx.recv()).await {
        Ok(Some(Frame::Error { code, .. })) => assert_eq!(code, "token_expired"),
        other => panic!("过期 hello 应被 token_expired 拒：{other:?}"),
    }
    // 读到错误码即断开（真实客户端行为），让服务端 reject_hello 的等待 promptly 收尾。
    drop(ctrl_tx);
    ctrl_rx.close();

    // 概览告警位：token-expired 在列。
    let session = console_session(&client, &edge).await;
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/overview",
        &session,
        None,
    )
    .await;
    let overview: serde_json::Value = serde_json::from_slice(&body).expect("概览");
    assert!(
        overview["server"]["version"].as_str().is_some(),
        "概览带版本"
    );
    let alerts = overview["alerts"].as_array().expect("alerts");
    assert!(
        alerts
            .iter()
            .any(|alert| alert["kind"] == "token-expired" && alert["instanceId"] == "i-ttl"),
        "过期告警应在列：{alerts:?}"
    );

    // console 轮换（ttlDays=30）：新 token 生效、旧的拒绝、expiresAt 落库。
    let (status, _, body) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-ttl/rotate",
        Some(&session),
        serde_json::json!({"ttlDays": 30}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rotated: serde_json::Value = serde_json::from_slice(&body).expect("轮换响应");
    let new_token = rotated["token"].as_str().expect("新 token").to_owned();
    let expires_at = rotated["expiresAt"].as_i64().expect("expiresAt");
    assert!(expires_at > qx_server::db::unix_now() + 29 * 86400);
    let (status, _, _) = request(
        &client,
        &edge,
        "GET",
        "/api/sync/changes?cursor=0",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let builder = Request::builder()
        .method("GET")
        .uri(format!("http://{}/api/sync/changes?cursor=0", edge.addr))
        .header(header::AUTHORIZATION, format!("Bearer {new_token}"));
    let response = client
        .request(builder.body(axum::body::Body::empty()).expect("请求合法"))
        .await
        .expect("请求成功");
    assert_eq!(response.status(), StatusCode::OK);
    // ttlDays 非法 → 400；未知实例 → 404。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-ttl/rotate",
        Some(&session),
        serde_json::json!({"ttlDays": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/instances/i-none/rotate",
        Some(&session),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---- B3 任务3：设置页（改口令/会话/踢会话）+ 设备改名 + 审计过滤 ----

/// 改口令：验旧 → 清全部会话 → 当前浏览器换新会话；会话列表只列本人，踢会话按哈希。
#[tokio::test]
async fn 设置页改口令与会话治理() {
    let edge = start_edge().await;
    let client = http_client();
    let session = console_session(&client, &edge).await;

    // me 带用户名（页脚不再硬编码）。
    let (_, _, body) =
        request_with_session(&client, &edge, "GET", "/console/api/me", &session, None).await;
    let me: serde_json::Value = serde_json::from_slice(&body).expect("me");
    assert_eq!(me["username"], "admin");

    // 旧密码错 → 401；新密码太短 → 400。
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/password",
        Some(&session),
        serde_json::json!({"currentPassword": "wrong", "newPassword": "newpass-123"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/password",
        Some(&session),
        serde_json::json!({"currentPassword": "pass-123456", "newPassword": "short"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 改密成功 → 新会话 cookie；旧会话立即失效。
    let (status, headers, _) = json_post(
        &client,
        &edge,
        "/console/api/password",
        Some(&session),
        serde_json::json!({"currentPassword": "pass-123456", "newPassword": "newpass-123"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fresh = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(fresh.starts_with("qx_session="));
    let (status, _, _) =
        request_with_session(&client, &edge, "GET", "/console/api/me", &session, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "旧会话被清");
    let (status, _, _) =
        request_with_session(&client, &edge, "GET", "/console/api/me", &fresh, None).await;
    assert_eq!(status, StatusCode::OK);

    // 再登录一张会话 → 列表两条，current 标记本浏览器。
    let (status, headers, _) = json_post(
        &client,
        &edge,
        "/console/api/login",
        None,
        serde_json::json!({"username": "admin", "password": "newpass-123"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let other = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .to_owned();
    let (_, _, body) =
        request_with_session(&client, &edge, "GET", "/console/api/sessions", &fresh, None).await;
    let list: serde_json::Value = serde_json::from_slice(&body).expect("会话列表");
    let sessions = list["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 2);
    let current = sessions
        .iter()
        .find(|item| item["current"] == true)
        .expect("current 标记");
    let other_hash = sessions
        .iter()
        .find(|item| item["current"] != true)
        .expect("另一张会话")["tokenHash"]
        .as_str()
        .expect("hash")
        .to_owned();
    assert!(current["tokenHash"].as_str().is_some());

    // 踢掉另一张 → 其会话失效；再踢 → 404；非法哈希 → 400。
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "DELETE",
        &format!("/console/api/sessions/{other_hash}"),
        &fresh,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) =
        request_with_session(&client, &edge, "GET", "/console/api/me", &other, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "被踢会话失效");
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "DELETE",
        &format!("/console/api/sessions/{other_hash}"),
        &fresh,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = request_with_session(
        &client,
        &edge,
        "DELETE",
        "/console/api/sessions/not-a-hash",
        &fresh,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// 设备改名 + 审计按类/按实例/时间窗过滤（CSV 同过滤）。
#[tokio::test]
async fn 设备改名与审计过滤增强() {
    let edge = start_edge().await;
    let client = http_client();
    let token = edge.db.import_device("旧名", None).expect("预置设备");
    let device_id = edge.db.devices()[0].id.clone();
    let session = console_session(&client, &edge).await;

    // 改名：空名 400；未知设备 404；成功只动名字。
    let (status, _, _) = json_post(
        &client,
        &edge,
        &format!("/console/api/devices/{device_id}/rename"),
        Some(&session),
        serde_json::json!({"name": "  "}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = json_post(
        &client,
        &edge,
        "/console/api/devices/dev-none/rename",
        Some(&session),
        serde_json::json!({"name": "新名"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = json_post(
        &client,
        &edge,
        &format!("/console/api/devices/{device_id}/rename"),
        Some(&session),
        serde_json::json!({"name": "新名"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edge.db.devices()[0].name, "新名");
    // 凭据不受改名影响。
    assert!(edge.db.device_auth(&token).is_some());

    // 审计过滤：按实例。
    edge.db.audit("test.alpha", Some("i-a"), None, "{}");
    edge.db.audit("test.beta", Some("i-b"), None, "{}");
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/audit?instance=i-a&type=test",
        &session,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("审计页");
    let events = page["events"].as_array().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "test.alpha");
    // 时间窗：until 早于现在 → 刚写的事件不在窗内。
    let past = qx_server::db::unix_now() - 3600;
    let (_, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        &format!("/console/api/audit?type=test&until={past}"),
        &session,
        None,
    )
    .await;
    let page: serde_json::Value = serde_json::from_slice(&body).expect("审计页");
    assert_eq!(page["events"].as_array().expect("events").len(), 0);
    // CSV 带同一过滤。
    let (status, _, body) = request_with_session(
        &client,
        &edge,
        "GET",
        "/console/api/audit.csv?instance=i-b&type=test",
        &session,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csv = String::from_utf8(body.to_vec()).expect("utf8");
    assert!(csv.contains("test.beta"));
    assert!(!csv.contains("test.alpha"));
}
