//! Hub：在线实例注册表 + 抢占 + 配对/舰队 + 流路由（docs/19 §4.5、§6）。
//!
//! 服务端是不动点（§3.4）：实例（千寻）与消费端（手机/边缘）各自连接、各自保活，
//! hub 只做按请求桥接。实例连接的完整生命周期（hello 校验 → 会话 → 断线/抢占）
//! 都在 `run_instance_session`。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::crypto;
use crate::db::{Db, InstanceRow, MailError};
use crate::governance::{GovConfig, Governance};
use crate::protocol::{Frame, InstanceMeta, MailItem, Role};
use crate::transport::TunnelChannels;

/// 隧道侧最长静默（心跳 20s，60s 未见任何帧即判定断线）。
const HEARTBEAT_SILENCE: Duration = Duration::from_secs(60);
/// 等 hello 的超时。
const HELLO_TIMEOUT: Duration = Duration::from_secs(60);

struct InstanceConn {
    name: String,
    meta: InstanceMeta,
    ctrl: mpsc::Sender<Frame>,
    streams: yamux::Control,
    /// edge.auth 盖章密钥（docs/19 §4.3：转发请求时注入 X-QX-Edge）。
    edge_secret: Option<String>,
    /// 抢占击杀开关：新连接注册时唤醒旧会话退出（不依赖 yamux close 的传播时机）。
    kill: std::sync::Arc<tokio::sync::Notify>,
    /// 抢占代际：注册时分配；会话退出时只有当代代际才能注销。
    generation: u64,
}

pub struct Hub {
    db: Arc<Db>,
    gov: Arc<Governance>,
    inner: Mutex<HubInner>,
    /// 静默判定窗口。抽成字段是为了让测试能用毫秒级窗口验证续期语义，
    /// 而不必让整个测试套件跑满 60s。
    heartbeat_silence: Duration,
}

struct HubInner {
    online: HashMap<String, InstanceConn>,
    generation: u64,
}

/// 打开数据流的失败原因。
#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    Offline,
    Transport(String),
}

impl Hub {
    pub fn new(db: Arc<Db>, gov_config: GovConfig) -> Arc<Self> {
        Self::with_silence(db, gov_config, HEARTBEAT_SILENCE)
    }

    /// 测试用：把静默窗口调成毫秒级，免得整条会话都要跑满 60s。
    pub fn with_silence(db: Arc<Db>, gov_config: GovConfig, window: Duration) -> Arc<Self> {
        Arc::new(Self {
            db,
            gov: Governance::new(gov_config),
            inner: Mutex::new(HubInner {
                online: HashMap::new(),
                generation: 0,
            }),
            heartbeat_silence: window,
        })
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    pub fn governance(&self) -> &Arc<Governance> {
        &self.gov
    }

    /// 舰队快照：库中全部实例 + 在线状态/元信息（docs/19 v5.3）。
    pub fn fleet(&self) -> Vec<crate::protocol::FleetInstance> {
        let inner = self.inner.lock().expect("hub 锁");
        self.db
            .instances()
            .into_iter()
            .map(|row| {
                let conn = inner.online.get(&row.id);
                crate::protocol::FleetInstance {
                    id: row.id.clone(),
                    name: conn.map(|c| c.name.clone()).unwrap_or(row.name),
                    online: conn.is_some(),
                    qianxun: conn.map(|c| c.meta.qianxun.clone()),
                    dsh: conn.and_then(|c| c.meta.dsh.clone()),
                }
            })
            .collect()
    }

    /// 边缘盖章密钥（X-QX-Edge）。
    pub fn edge_secret(&self, instance: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("hub 锁")
            .online
            .get(instance)
            .and_then(|conn| conn.edge_secret.clone())
    }

    /// 在线实例集合（/metrics 用）。
    pub fn online_ids(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("hub 锁")
            .online
            .keys()
            .cloned()
            .collect()
    }

    /// 向目标实例开一条 yamux 流（web 反代的数据面入口）。
    pub async fn open_stream(&self, instance: &str) -> Result<yamux::Stream, OpenError> {
        let mut control = {
            let inner = self.inner.lock().expect("hub 锁");
            inner
                .online
                .get(instance)
                .map(|conn| conn.streams.clone())
                .ok_or(OpenError::Offline)?
        };
        control
            .open_stream()
            .await
            .map_err(|cause| OpenError::Transport(cause.to_string()))
    }

    /// 广播一次配对成功（在线实例各收一条，更新设备清单副本）。
    pub fn notify_pair_granted(&self, device_id: &str, name: &str) {
        let frame = Frame::PairGranted {
            device_id: device_id.to_owned(),
            name: name.to_owned(),
        };
        let inner = self.inner.lock().expect("hub 锁");
        for conn in inner.online.values() {
            let _ = conn.ctrl.try_send(frame.clone());
        }
    }

    /// 注册（含抢占）：新连接替换旧连接——旧会话被 Notify 唤醒后自行退出（docs/19 §4.1）。
    fn register(
        &self,
        id: &str,
        name: String,
        meta: InstanceMeta,
        ctrl: mpsc::Sender<Frame>,
        streams: yamux::Control,
    ) -> (u64, std::sync::Arc<tokio::sync::Notify>) {
        let mut inner = self.inner.lock().expect("hub 锁");
        inner.generation += 1;
        let generation = inner.generation;
        let kill = std::sync::Arc::new(tokio::sync::Notify::new());
        if let Some(old) = inner.online.insert(
            id.to_owned(),
            InstanceConn {
                name,
                meta,
                ctrl,
                streams,
                edge_secret: None,
                kill: kill.clone(),
                generation,
            },
        ) {
            // 抢占三保险：击杀旧会话 + 关旧隧道 + 旧 ctrl 通道自然关闭。
            old.kill.notify_one();
            let mut old_streams = old.streams;
            tokio::spawn(async move {
                let _ = old_streams.close().await;
            });
        }
        (generation, kill)
    }

    fn set_edge_secret(&self, id: &str, secret: String) {
        let mut inner = self.inner.lock().expect("hub 锁");
        if let Some(conn) = inner.online.get_mut(id) {
            conn.edge_secret = Some(secret);
        }
    }

    fn unregister(&self, id: &str, generation: u64) {
        let mut inner = self.inner.lock().expect("hub 锁");
        if inner
            .online
            .get(id)
            .is_some_and(|conn| conn.generation == generation)
        {
            inner.online.remove(id);
        }
    }

    /// 控制台断开：唤醒目标会话让其退出，复用抢占的击杀机制（docs/34 §3 真·断开）。
    /// 会话循环自行 unregister 并记 instance.offline；代际守卫保证断开后立刻重连
    /// 的新连接不会被旧会话的退出误删。返回是否命中在线连接（离线/未预置 → false）。
    pub fn disconnect_instance(&self, id: &str) -> bool {
        let (kill, mut streams) = {
            let inner = self.inner.lock().expect("hub 锁");
            let Some(conn) = inner.online.get(id) else {
                return false;
            };
            (conn.kill.clone(), conn.streams.clone())
        };
        kill.notify_one();
        tokio::spawn(async move {
            let _ = streams.close().await;
        });
        true
    }

    /// 服务端签发配对码（千寻 pair.create 或 admin CLI 均可发起；服务器级，docs/19 §4.4）。
    pub fn create_pair_offer(&self, issued_via: &str) -> Result<(String, i64), String> {
        self.db.create_pair_code(issued_via)
    }

    /// 兑换配对码 → 服务器级设备（返回明文 token，只此一次可见）。
    pub fn redeem_pair(&self, code: &str, name: &str) -> Result<(String, String), String> {
        self.db.redeem_pair_code(code).map_err(str::to_owned)?;
        let device_id = format!("dev-{}", crypto::random_hex(6));
        let token = format!("dv_{}", crypto::random_hex(32));
        self.db.add_device(&device_id, name, &token)?;
        // 回填码 → 设备，控制台的配对弹层才知道「配对成了哪台」。
        self.db.bind_pair_device(code, &device_id);
        self.db.audit("pair.grant", None, Some(&device_id), "{}");
        self.notify_pair_granted(&device_id, name);
        Ok((device_id, token))
    }

    /// 投递一封信（R5 信箱入口）：先落 outbox（校验/容量/写入在 db 层原子完成），
    /// 目标在线则即时 push 并标记已投递；离线静默暂存，等目标上线 boxed。
    /// 返回信件 id（错误转 Error 帧的 code 由会话循环处理）。
    pub fn mail_send(
        &self,
        from: &str,
        to: &str,
        kind: &str,
        payload: &serde_json::Value,
    ) -> Result<String, MailError> {
        // 栅栏在写库前就拉起：序列化文本长度即入库长度（容量口径一致）。
        let text = payload.to_string();
        let id = self.db.mail_send(from, to, kind, &text)?;
        if let Some(item) = self.mail_try_push(&id, from, to, kind, payload) {
            self.db.mail_mark_delivered(&[item.id]);
        }
        Ok(id)
    }

    /// 在线即推：目标连接的控制队列 `try_send` 一帧 MailPush。队列满/掉线都
    /// 返回 None——那封信留在 outbox 里，靠下次上线的 boxed 重投兜底。
    fn mail_try_push(
        &self,
        id: &str,
        from: &str,
        to: &str,
        kind: &str,
        payload: &serde_json::Value,
    ) -> Option<MailItem> {
        let frame = Frame::MailPush {
            id: id.to_owned(),
            from: from.to_owned(),
            kind: kind.to_owned(),
            payload: payload.clone(),
        };
        let inner = self.inner.lock().expect("hub 锁");
        inner
            .online
            .get(to)?
            .ctrl
            .try_send(frame)
            .ok()
            .map(|_| MailItem {
                id: id.to_owned(),
                from: from.to_owned(),
                kind: kind.to_owned(),
                payload: payload.clone(),
                created_at: crate::db::unix_now(),
            })
    }

    /// 上线投递：把目标全部未 ack 存量信以一帧 boxed 发出，并标记已投递。
    /// 无信时不发帧。返回投出的件数（测试断言用）。
    async fn deliver_mailbox(&self, to: &str, ctrl: &mpsc::Sender<Frame>) -> usize {
        let items = self.db.mail_unacked(to);
        if items.is_empty() {
            return 0;
        }
        let count = items.len();
        let ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
        let frame = Frame::MailBoxed { items };
        if ctrl.send(frame).await.is_ok() {
            self.db.mail_mark_delivered(&ids);
        }
        count
    }
}

/// 拒绝 hello：发可行动错误码，然后保持隧道存活直到对端离开（2s 兜底）。
///
/// 不能发完就 `return`：那会立刻 drop `io`/`ctrl_tx`，泵任务的 io-EOF 分支
/// 可能抢在错误帧出队前 `break`，对端只看到断线、看不到错误码（实测
/// token_expired 集成测试因此收到 `Ok(None)`）。等待期间 `io` 仍被调用方
/// 持有不会 EOF，泵得以把错误帧真正写上线；对端读到后断开即返回。
async fn reject_hello(ctrl_tx: &mpsc::Sender<Frame>, code: &str, message: Option<&str>) {
    let _ = ctrl_tx
        .send(Frame::Error {
            code: code.into(),
            message: message.map(Into::into),
        })
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), ctrl_tx.closed()).await;
}

/// 实例会话：hello 校验 → 注册 → 控制帧/数据流循环 → 断线或被抢占退出。
///
/// 在 web.rs 的 /qx-ws 升级处 spawn；`duplex_pair` 载体下集成测试也走这一个入口。
pub async fn run_instance_session(hub: Arc<Hub>, channels: TunnelChannels) {
    let TunnelChannels {
        ctrl_tx,
        ctrl_rx,
        io,
    } = channels;
    let mut ctrl_rx = ctrl_rx;

    // 1) hello：必须是 instance 角色 + 预置表内 + 凭据正确（fail-closed）。
    let hello = tokio::select! {
        frame = ctrl_rx.recv() => frame,
        _ = tokio::time::sleep(HELLO_TIMEOUT) => None,
    };
    let Some(Frame::Hello {
        role: Role::Instance,
        instance_id,
        instance_token,
        meta,
        ..
    }) = hello
    else {
        reject_hello(&ctrl_tx, "bad_hello", Some("首帧必须是 instance hello")).await;
        return;
    };
    let (Some(id), Some(token)) = (instance_id, instance_token) else {
        reject_hello(&ctrl_tx, "bad_hello", Some("缺少 id/token")).await;
        return;
    };
    let row: Option<InstanceRow> = hub.db().instances().into_iter().find(|row| row.id == id);
    let Some(row) = row else {
        reject_hello(
            &ctrl_tx,
            "unknown_instance",
            Some("实例未预置（fail-closed，无自动注册）"),
        )
        .await;
        return;
    };
    // TTL（B3 任务4）：过期先于哈希比对给出可行动的错误码，console 据此提示轮换。
    if row.expires_at.is_some_and(|at| at <= crate::db::unix_now()) {
        reject_hello(
            &ctrl_tx,
            "token_expired",
            Some("实例令牌已过期，请在控制台轮换"),
        )
        .await;
        return;
    }
    if !hub.db().instance_auth(&id, &token) {
        reject_hello(&ctrl_tx, "bad_token", None).await;
        return;
    }

    // 2) 数据面：yamux（Client 模式——流由本端即边缘发起，实例侧被动接受；docs/19 §4.5）。
    //    字节流载体 = duplex（tokio io），compat 直连（见 transport.rs 教训记录）。
    let mut connection = yamux::Connection::new(
        tokio_util::compat::TokioAsyncReadCompatExt::compat(io),
        yamux::Config::default(),
        yamux::Mode::Client,
    );
    let streams = connection.control();
    let (generation, kill) = hub.register(
        &id,
        row.name.clone(),
        meta.clone().unwrap_or_default(),
        ctrl_tx.clone(),
        streams,
    );
    hub.db().touch_instance(&id);
    // 上线事件：概览「24h 重连次数」告警的数据源（与 offline 对称）。
    hub.db().audit("instance.online", Some(&id), None, "{}");
    let _ = ctrl_tx
        .send(Frame::Welcome {
            server_version: crate::version().to_owned(),
            heartbeat_ms: 20_000,
            features: vec![
                crate::protocol::features::FLEET.into(),
                crate::protocol::features::SYNC.into(),
                crate::protocol::features::MAILBOX.into(),
            ],
        })
        .await;

    // 上线投递：把欠着未 ack 的存量信一次 boxed 交付（at-least-once 的第一半）。
    hub.deliver_mailbox(&id, &ctrl_tx).await;

    // 3) 会话循环。
    //
    // 静默判定的是「距上一次收到任何帧多久」，不是「连了多久」。
    // 这里每轮循环重建一个 timeout，续期就自然发生了；早先写成一个
    // 60s 固定 ticker（`silence.tick()`，且从不 reset），于是无论有没有
    // 流量都在整 60s 处断链——心跳每 20s 照发也救不回来，实测线上实例
    // 稳定地每分钟掉线一次、概览页在 1/1 与 0/1 之间来回跳。
    let silence = hub.heartbeat_silence;
    loop {
        tokio::select! {
            // 抢占击杀：被新连接替换时立即退出。
            () = kill.notified() => break,
            frame = tokio::time::timeout(silence, ctrl_rx.recv()) => {
                match frame {
                    // 真静默：整整一个 HEARTBEAT_SILENCE 没有任何帧。
                    Err(_elapsed) => break,
                    // 控制通道关闭。
                    Ok(None) => break,
                    Ok(Some(frame)) => match frame {
                    Frame::Ping => {
                        if ctrl_tx.send(Frame::Pong).await.is_err() {
                            break;
                        }
                    }
                    Frame::EdgeAuth { secret } => hub.set_edge_secret(&id, secret),
                    Frame::PairCreate => {
                        match hub.create_pair_offer(&id) {
                            Ok((code, expires_at)) => {
                                if ctrl_tx
                                    .send(Frame::PairOffered { code, expires_at })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Err(cause) => {
                                let _ = ctrl_tx
                                    .send(Frame::Error {
                                        code: "pair_create_failed".into(),
                                        message: Some(cause),
                                    })
                                    .await;
                            }
                        }
                    }
                    Frame::DeviceList => {
                        let _ = ctrl_tx.send(Frame::DeviceSnapshot { devices: hub.db().devices() }).await;
                    }
                    Frame::DeviceRevoke { device_id } => {
                        let _ = hub.db().revoke_device(&device_id, "instance");
                        let _ = ctrl_tx.send(Frame::DeviceSnapshot { devices: hub.db().devices() }).await;
                    }
                    Frame::FleetGet => {
                        let _ = ctrl_tx.send(Frame::FleetSnapshot { instances: hub.fleet() }).await;
                    }
                    Frame::MailSend { to, kind, payload } => {
                        if let Err(cause) = hub.mail_send(&id, &to, &kind, &payload) {
                            let message = match &cause {
                                MailError::UnknownTarget => {
                                    Some(format!("目标实例 {to} 不在预置表"))
                                }
                                MailError::Full => {
                                    Some(format!("目标 {to} 的未 ack 信件已达上限"))
                                }
                                MailError::PayloadTooLarge => Some(format!(
                                    "payload 超过 {} 字节上限；大件请走 blob",
                                    crate::db::MAIL_PAYLOAD_MAX
                                )),
                                MailError::Db(detail) => Some(detail.clone()),
                            };
                            let _ = ctrl_tx
                                .send(Frame::Error {
                                    code: cause.error_code().to_owned(),
                                    message,
                                })
                                .await;
                        }
                        // 成功静默：在线方已收到 push，发送方无须确认帧。
                    }
                    Frame::MailAck { ids } => {
                        // 静默成功：只写 acked_at，无回帧（docs/19 §4 克制原则）。
                        hub.db().mail_ack(&ids);
                    }
                    // 其余帧（device 侧/未用）忽略：向前兼容。
                    _ => {}
                }
                }
            }
            stream = connection.next_stream() => {
                match stream {
                    Ok(Some(_unexpected)) => { /* 实例不该开入站流：yamux 自动回收 */ }
                    Ok(None) => break,
                    Err(_cause) => break,
                }
            }
        }
    }

    hub.unregister(&id, generation);
    hub.db().audit("instance.offline", Some(&id), None, "{}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::PairState;

    fn hub() -> Arc<Hub> {
        let db = Db::open_in_memory().expect("内存库");
        Hub::new(Arc::new(db), GovConfig::default())
    }

    #[test]
    fn fleet离线实例来自库() {
        let hub = hub();
        hub.db().add_instance("i1", "书房主机").expect("建档");
        let fleet = hub.fleet();
        assert_eq!(fleet.len(), 1);
        assert!(!fleet[0].online);
        assert_eq!(fleet[0].name, "书房主机");
    }

    #[test]
    fn 配对码签发与兑换() {
        let hub = hub();
        let (code, _) = hub.create_pair_offer("admin").expect("上架");
        let (device_id, token) = hub.redeem_pair(&code, "我的手机").expect("兑换");
        assert!(device_id.starts_with("dev-"));
        // 设备凭据带 dv_ 前缀（控制台「凭据」列要能一眼认出是哪一枚）。
        assert!(token.starts_with("dv_"), "设备 token 带 dv_ 前缀：{token}");
        assert!(hub.db().device_auth(&token).is_some());
        assert!(hub.redeem_pair(&code, "again").is_err(), "一次性");
        // 码 → 设备回填：控制台的配对弹层要能显示「配对成了哪台」。
        assert_eq!(
            hub.db().pair_state(&code),
            PairState::Used {
                device_name: Some("我的手机".to_owned())
            }
        );
    }
}
