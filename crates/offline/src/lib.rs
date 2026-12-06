//! FluxCloud 离线下载 capability：云端服务器替用户下载，完成后把文件取回本机。
//!
//! 数据全部来自本机 agent（`agent.offline.*`），本 crate 只依赖能力端口与 `fluxdown_protocol`。

mod actions;
mod batch;
pub mod commands;
mod dialogs;
mod model;
mod pages;
mod strings;
mod view;

use std::{future::Future, pin::Pin};

use fluxdown_protocol::{
    OfflineCreateParams, OfflineCreateResultDto, OfflineFetchParams, OfflineFetchResultDto,
    OfflineListParams, OfflineQuotaDto, OfflineTaskDto, OfflineTaskPageDto, RpcErrorData,
};

pub use view::{LAYOUT_PREF, OfflineHost, OfflineView, PrefAction, WindowAction};

/// 其他入口（新建下载窗口「下载到 → 云端离线下载」）交给离线下载页新建的一条链接。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineLink {
    /// http(s) 直链或磁力链接；其他形状按「来源无效」计入失败。
    pub url: String,
    /// 云端任务名；`None` = 由云端按来源推断。
    pub name: Option<String>,
    /// 取源请求上下文（Cookie / 请求头 / UA / 来源页 / HTTP 认证）；只对 http(s) 直链有效。
    pub request: Option<fluxdown_protocol::OfflineHttpRequestDto>,
    /// 外部捕获事务 id；只对 http(s) 直链有效，agent 以捕获的原请求为底建任务并结束该事务。
    /// 没有随新建送出的（来源无效、非 http、整批提前结束、请求失败）由本页释放。
    pub capture_id: Option<String>,
}

pub type PortFuture<T> = Pin<Box<dyn Future<Output = Result<T, RpcErrorData>> + Send + 'static>>;

/// 离线下载页调用 agent 的端口（`agent.offline.*`），由 app 注入实现。
pub trait OfflinePort: Send + Sync {
    /// `agent.offline.quota`：账户额度与开通状态；未登录返回 `signedIn: false`。
    fn quota(&self) -> PortFuture<OfflineQuotaDto>;
    /// `agent.offline.list`：任务分页，未登录返回 `signedIn: false`。
    fn list(&self, params: OfflineListParams) -> PortFuture<OfflineTaskPageDto>;
    /// `agent.offline.create`：新建任务；同一来源已有任务时返回它（`created: false`）。
    fn create(&self, params: OfflineCreateParams) -> PortFuture<OfflineCreateResultDto>;
    /// `agent.offline.get`：单个任务（含文件清单）。
    fn get(&self, task_id: String) -> PortFuture<OfflineTaskDto>;
    /// `agent.offline.delete`：删除任务及其云端文件。
    fn delete(&self, task_id: String) -> PortFuture<()>;
    /// `agent.offline.fetch`：把已完成任务的文件取回本机。
    fn fetch(&self, params: OfflineFetchParams) -> PortFuture<OfflineFetchResultDto>;
    /// 释放一个外部捕获事务（`agent.capture.resolve`，`accepted: false, failed: true`，记 `failed`）：
    /// 离线下载没有把它交给 `create` 时，浏览器扩展按失败回退，agent 不留悬挂事务。事务已被结束时
    /// 返回 `NotFound`。
    fn release_capture(&self, transaction_id: String) -> PortFuture<()>;
}
