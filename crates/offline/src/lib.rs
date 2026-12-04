//! FluxCloud 离线下载 capability：云端服务器替用户下载，完成后把文件取回本机。
//!
//! 数据全部来自本机 agent（`agent.offline.*`），本 crate 只依赖能力端口与 `fluxdown_protocol`。

mod actions;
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
}
