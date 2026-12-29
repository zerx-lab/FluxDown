//! 传输无关的连接抽象：session 核心只依赖这里的 trait，本地（进程内 agent）与远端
//! （WebSocket `/rpc`）各自实现；单元测试用脚本化的内存实现。

use std::sync::Arc;

use async_trait::async_trait;
use fluxdown_protocol::method::{DAEMON_TASK_RECORD_FLV, dispatch_task_id_pointer};
use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, EventFrame, RpcErrorData, RpcErrorObject, RpcRequest,
    RpcResponse, ServiceHello,
};
use serde_json::Value;

use crate::error::{FluxError, HostErrorDto};

/// 一次协议调用的失败。
#[derive(Clone, Debug)]
pub(crate) struct CallError {
    pub error: Box<FluxError>,
    /// 主机给出的应用错误，或本机得出的等价结论。[`FluxError`] 只保留外壳用到的部分，
    /// 界面要靠其余字段判断（例如是否确定没有送达）。
    pub data: Option<Box<RpcErrorData>>,
}

impl From<RpcErrorObject> for CallError {
    fn from(error: RpcErrorObject) -> Self {
        Self {
            data: error.data.clone().map(Box::new),
            error: Box::new(error.into()),
        }
    }
}

impl From<FluxError> for CallError {
    fn from(error: FluxError) -> Self {
        Self {
            error: Box::new(error),
            data: None,
        }
    }
}

impl From<CallError> for FluxError {
    fn from(error: CallError) -> Self {
        *error.error
    }
}

/// 一条已握手连接上的 RPC 调用端（可并发共享）。
#[async_trait]
pub(crate) trait Caller: Send + Sync {
    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value, CallError>;

    /// 同 [`Self::request`]，只留外壳用到的错误信息。
    async fn call(&self, method: &str, params: Option<Value>) -> Result<Value, FluxError> {
        Ok(self.request(method, params).await?)
    }
}

pub(crate) fn uncertain_dispatch(message: impl Into<String>) -> CallError {
    RpcErrorObject::application(message, RpcErrorData::dispatch_delivery_uncertain()).into()
}

pub(crate) fn call_result(method: &str, response: RpcResponse) -> Result<Value, CallError> {
    let recording = method == DAEMON_TASK_RECORD_FLV;
    let receipt = if recording {
        Some("/taskId")
    } else {
        dispatch_task_id_pointer(method)
    };
    match response {
        RpcResponse::Success(success)
            if receipt.is_some_and(|pointer| {
                !success
                    .result
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.trim().is_empty())
            }) =>
        {
            if recording {
                Err(RpcErrorObject::application(
                    "recording receipt has no task ID",
                    RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
                        .with_reason(ErrorReason::RpcReplyLost),
                )
                .into())
            } else {
                Err(uncertain_dispatch("dispatch receipt has no task ID"))
            }
        }
        RpcResponse::Success(success) => Ok(success.result),
        RpcResponse::Failure(failure)
            if !recording
                && receipt.is_some()
                && failure.error.is_dispatch_delivery_uncertain() =>
        {
            Err(uncertain_dispatch(failure.error.message))
        }
        RpcResponse::Failure(failure) => {
            let mut error = CallError::from(failure.error);
            if !recording && receipt.is_some() {
                // 前一分支已排除「不确定」。协议级拒绝不带 `data`，也要让界面知道确定没有送达。
                let data = error
                    .data
                    .map_or_else(|| error.error.to_data(), |data| *data);
                error.data = Some(Box::new(data.confirm_dispatch_rejection()));
            }
            Err(error)
        }
    }
}

/// 连接上的事件流：独占读取。
#[async_trait]
pub(crate) trait EventSource: Send {
    async fn next(&mut self) -> LinkEvent;

    /// Take a transport close already observed, even if buffered events precede it.
    fn take_close(&mut self) -> Option<CloseInfo> {
        None
    }
}

/// 事件流的下一项。
#[derive(Debug)]
pub(crate) enum LinkEvent {
    Frame(Box<EventFrame>),
    /// 事件丢失（本地广播落后）：必须在新连接上重同步。
    Lagged,
    Closed(CloseInfo),
}

/// 连接结束的原因。
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum CloseInfo {
    /// 服务端广播队列溢出（close code 4009）：立即重连并重拉快照，不退避。
    EventGap,
    /// Forwarded capabilities changed. Negotiate a fresh hello.
    CapabilitiesChanged,
    /// 服务按 `system.shutdown` 退出（close reason `service-quit`）：停止重连。
    ServiceQuit,
    /// 其余断线：指数退避后重连。
    Lost(String),
}

/// 握手成功的连接。
pub(crate) struct Established {
    pub hello: ServiceHello,
    pub caller: Arc<dyn Caller>,
    pub events: Box<dyn EventSource>,
}

/// 建连失败。
#[derive(Debug)]
pub(crate) enum ConnectFailure {
    /// 不可恢复（鉴权失败、协议不兼容、主机已退出）。
    Fatal(HostErrorDto),
    /// 可恢复（网络不可达、握手超时……），带说明。
    Retry(String),
}

/// 建立连接并完成 `system.hello`。`hello` 是已构造好的首帧请求。
#[async_trait]
pub(crate) trait Connector: Send + Sync {
    async fn connect(&self, hello: RpcRequest) -> Result<Established, ConnectFailure>;
}
