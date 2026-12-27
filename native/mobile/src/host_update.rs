//! 只用于更新主机的连接。
//!
//! 会话要求主机协议与本应用相等（见 [`crate::driver`]），因此手机升级后，尚未升级的主机打不开
//! 会话。握手本身允许版本不同，而更新只依赖 `agent.update.*` 与 `updateChanged`，这里就只做这两件
//! 事：不取快照，不处理任务事件，也不声明界面能力（否则主机会把选择请求推给这条连接）。
//!
//! 主机安装后会重启，连接随之结束。本连接不重连：是否更新成功由重新打开会话的结果判断。

use std::sync::Arc;

use fluxdown_protocol::method::{AGENT_UPDATE_CANCEL, AGENT_UPDATE_CHECK, AGENT_UPDATE_INSTALL};
use fluxdown_protocol::{
    AgentEvent, PROTOCOL_VERSION, ServiceEvent, UpdateCheckParams, UpdateStatusDto,
};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::dto::HostInfoDto;
use crate::error::FluxError;
use crate::link::{Caller, ConnectFailure, Connector, Established, EventSource, LinkEvent};
use crate::session::hello_request;

/// 引入 `agent.update.*` 的协议版本。不用 `MIN_PROTOCOL_VERSION`：它限制的是完整会话，提高之后
/// 被挡在外面的旧主机正需要从这里更新。
const UPDATE_PROTOCOL_VERSION: u32 = 8;

/// 到一台主机的更新专用连接。由 [`crate::FluxCore::open_host_update`] 创建；丢弃即断开。
#[derive(uniffi::Object)]
pub struct HostUpdateLink {
    host: HostInfoDto,
    caller: Arc<dyn Caller>,
    /// 最近一次更新状态的 JSON。只保留最新值，读得慢也不积压。
    statuses: Mutex<watch::Receiver<String>>,
    closed: CancellationToken,
}

/// 连接、鉴权并完成握手。两端协议没有交集时，主机拒绝握手，以 `ProtocolIncompatible` 失败。
pub(crate) async fn open(
    runtime: &Handle,
    connector: &dyn Connector,
) -> Result<Arc<HostUpdateLink>, FluxError> {
    let request = hello_request(UPDATE_PROTOCOL_VERSION, Vec::new())?;
    let Established {
        hello,
        caller,
        events,
    } = connector
        .connect(request)
        .await
        .map_err(|failure| match failure {
            ConnectFailure::Fatal(error) => error.into(),
            ConnectFailure::Retry(reason) => FluxError::transport(reason),
        })?;
    let (statuses_tx, statuses_rx) = watch::channel(String::new());
    let closed = CancellationToken::new();
    runtime.spawn(forward_statuses(events, statuses_tx, closed.clone()));
    Ok(Arc::new(HostUpdateLink {
        host: HostInfoDto::from(&hello),
        caller,
        statuses: Mutex::new(statuses_rx),
        closed,
    }))
}

/// 保留主机推送的最新更新状态，丢弃其余事件。连接结束时返回，发送端随之释放。
async fn forward_statuses(
    mut events: Box<dyn EventSource>,
    statuses: watch::Sender<String>,
    closed: CancellationToken,
) {
    loop {
        let event = tokio::select! {
            () = closed.cancelled() => return,
            event = events.next() => event,
        };
        match event {
            LinkEvent::Frame(frame) => {
                let ServiceEvent::Agent(AgentEvent::UpdateChanged(status)) = frame.event else {
                    continue;
                };
                match encode_status(&status) {
                    Ok(json) => {
                        statuses.send_replace(json);
                    }
                    Err(error) => tracing::warn!(%error, "dropping a host update status"),
                }
            }
            // 状态是最新值语义：丢掉的由下一次推送补上。
            LinkEvent::Lagged => {}
            LinkEvent::Closed(_) => return,
        }
    }
}

fn encode_status(status: &UpdateStatusDto) -> Result<String, FluxError> {
    serde_json::to_string(status)
        .map_err(|error| FluxError::internal(format!("encode update status failed: {error}")))
}

impl HostUpdateLink {
    async fn call(&self, method: &str, params: Option<Value>) -> Result<String, FluxError> {
        let reply = tokio::select! {
            biased;
            () = self.closed.cancelled() => return Err(FluxError::Closed),
            reply = self.caller.call(method, params) => reply?,
        };
        // 解码后重新编码：旧主机没有的字段在这里补上默认值，界面拿到的形状始终完整。
        let status = serde_json::from_value::<UpdateStatusDto>(reply)
            .map_err(|error| FluxError::internal(format!("undecodable update status: {error}")))?;
        encode_status(&status)
    }
}

impl Drop for HostUpdateLink {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl HostUpdateLink {
    /// 主机自报的版本与协议号。
    pub fn host(&self) -> HostInfoDto {
        self.host.clone()
    }

    /// 主机协议新于本应用：该更新的是应用，不是主机。
    pub fn host_is_newer(&self) -> bool {
        self.host.protocol_version > PROTOCOL_VERSION
    }

    /// 等待下一次更新状态（协议 `UpdateStatusDto` 的 JSON 文本），只给最新值；
    /// `None` = 连接已结束（主机重启、断线或 [`Self::disconnect`]）。
    pub async fn next_status(&self) -> Option<String> {
        let mut statuses = self.statuses.lock().await;
        let changed = tokio::select! {
            () = self.closed.cancelled() => return None,
            changed = statuses.changed() => changed,
        };
        match changed {
            Ok(()) => Some(statuses.borrow_and_update().clone()),
            Err(_) => None,
        }
    }

    /// 让主机检查更新，返回 `UpdateStatusDto` 的 JSON 文本。
    /// `channel`：`stable` / `frontier`；省略时用主机自己的渠道设置。
    pub async fn check(&self, channel: Option<String>) -> Result<String, FluxError> {
        let params = serde_json::to_value(UpdateCheckParams { channel })
            .map_err(|error| FluxError::internal(format!("encode update check failed: {error}")))?;
        self.call(AGENT_UPDATE_CHECK, Some(params)).await
    }

    /// 更新主机并重启它；更新包未下载时先下载。安装开始后主机重启，本连接随之结束。
    pub async fn install(&self) -> Result<String, FluxError> {
        self.call(AGENT_UPDATE_INSTALL, None).await
    }

    /// 取消主机上进行中的下载与待执行的安装。
    pub async fn cancel(&self) -> Result<String, FluxError> {
        self.call(AGENT_UPDATE_CANCEL, None).await
    }

    /// 断开连接。主机上已经开始的下载与安装不受影响。
    pub fn disconnect(&self) {
        self.closed.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fluxdown_protocol::method::AGENT_UPDATE_CHECK;
    use fluxdown_protocol::{AgentEvent, PROTOCOL_VERSION, UpdatePhase, UpdateStatusDto};
    use serde_json::{Value, json};
    use tokio::runtime::Handle;

    use super::{HostUpdateLink, open};
    use crate::error::FluxError;
    use crate::link::CloseInfo;
    use crate::projection::fixtures::frame;
    use crate::testkit::{LinkHandle, ScriptedConnector, agent_hello, deleted_frame, mock_link};

    async fn update_link(version: &str, protocol: u32) -> (Arc<HostUpdateLink>, LinkHandle) {
        let mut hello = agent_hello();
        hello.service_version = version.to_owned();
        hello.protocol_version = protocol;
        let connector = ScriptedConnector::default();
        let (link, handle) = mock_link(hello);
        connector.push(Ok(link));
        let link = open(&Handle::current(), &connector).await.expect("open");
        (link, handle)
    }

    fn json_of(status: &str) -> Value {
        serde_json::from_str(status).expect("status json")
    }

    #[tokio::test]
    async fn an_older_host_can_be_updated_without_a_snapshot() {
        let (link, handle) = update_link("0.6.14", PROTOCOL_VERSION - 1).await;
        assert_eq!(link.host().service_version, "0.6.14");
        assert!(!link.host_is_newer());

        // 旧主机的应答没有后来才增加的字段。
        handle.recorder.reply(
            AGENT_UPDATE_CHECK,
            Ok(json!({
                "phase": "available",
                "currentVersion": "0.6.14",
                "latestVersion": "0.6.15",
                "hasUpdate": true
            })),
        );
        let status = link
            .check(Some("frontier".to_owned()))
            .await
            .expect("check");
        let status = json_of(&status);
        assert_eq!(status["latestVersion"], "0.6.15");
        assert_eq!(status["installPending"], false);

        assert_eq!(
            handle.recorder.calls(),
            [(
                AGENT_UPDATE_CHECK.to_owned(),
                json!({ "channel": "frontier" })
            )]
        );
        assert_eq!(handle.recorder.snapshot_calls(), 0);
    }

    #[tokio::test]
    async fn a_newer_host_means_the_app_must_be_updated() {
        let (link, _handle) = update_link("9.0.0", PROTOCOL_VERSION + 1).await;
        assert!(link.host_is_newer());
    }

    #[tokio::test]
    async fn status_arrives_between_other_events_until_the_host_restarts() {
        let (link, handle) = update_link("0.6.14", PROTOCOL_VERSION - 1).await;
        handle.send_frame(deleted_frame(6, "unrelated"));
        handle.send_frame(frame(
            7,
            AgentEvent::UpdateChanged(UpdateStatusDto {
                phase: UpdatePhase::Installing,
                ..UpdateStatusDto::default()
            }),
        ));
        let status = link.next_status().await.expect("status");
        assert_eq!(json_of(&status)["phase"], "installing");

        handle.close(CloseInfo::Lost("service-restart".to_owned()));
        assert_eq!(link.next_status().await, None);
    }

    #[tokio::test]
    async fn disconnecting_releases_waiters_and_sends_nothing_more() {
        let (link, handle) = update_link("0.6.14", PROTOCOL_VERSION - 1).await;
        let waiting = tokio::spawn({
            let link = Arc::clone(&link);
            async move { link.next_status().await }
        });
        link.disconnect();
        assert_eq!(waiting.await.expect("waiter"), None);
        assert!(matches!(link.install().await, Err(FluxError::Closed)));
        assert!(handle.recorder.calls().is_empty());
        // 事件接收端释放后，套接字循环才会真正关闭连接。
        handle.events.closed().await;
    }
}
