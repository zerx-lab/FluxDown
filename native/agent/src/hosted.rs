//! 浏览器代管下载：字节由浏览器写盘（桌面浏览器经扩展，移动端由内置浏览器的外壳），daemon 只登记任务、
//! 镜像进度，写完后归档。
//!
//! `daemon.task.browser*` 不对 UI 会话开放（归档会搬走参数给出的任意路径），只有这里调用。

use std::sync::Arc;
use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, CreatedTask, DaemonBrowserDownloadCompleteParams,
    DaemonBrowserDownloadFailParams, DaemonBrowserDownloadProgressParams,
    DaemonBrowserDownloadProgressResult, DaemonBrowserDownloadStartParams, RpcErrorObject, TaskDto,
    method,
};
use serde_json::Value;

use crate::capture::CaptureService;
use crate::daemon_client::DaemonClient;

/// daemon 的慢调用名额占满时归档请求会被立即拒绝：隔这么久重试，共 [`ARCHIVE_ATTEMPTS`] 次。
/// 重试期间扩展的那条连接不处理别的消息，总时长须小于扩展端最短的请求超时（任务面板 3 秒）。
const ARCHIVE_RETRY_DELAY: Duration = Duration::from_millis(250);
pub(crate) const ARCHIVE_ATTEMPTS: u32 = 10;

/// 登记与收尾浏览器自己写盘的下载。
#[derive(Clone)]
pub struct HostedDownloads {
    daemon: Arc<DaemonClient>,
    capture: Arc<CaptureService>,
}

impl HostedDownloads {
    pub(crate) fn new(daemon: Arc<DaemonClient>, capture: Arc<CaptureService>) -> Self {
        Self { daemon, capture }
    }

    /// 登记一个「下载中」的任务，返回任务 id。没有给出目录或分类时与静默捕获用同一套偏好。
    ///
    /// # Errors
    /// daemon 不可用或拒绝登记。
    pub async fn start(
        &self,
        mut params: DaemonBrowserDownloadStartParams,
    ) -> Result<String, RpcErrorObject> {
        if params.save_dir.trim().is_empty() || params.category_route.is_none() {
            let (default_dir, route) = self.capture.silent_save_dir_and_category_route();
            if params.save_dir.trim().is_empty() {
                params.save_dir = default_dir;
            }
            if params.category_route.is_none() {
                params.category_route = route;
            }
        }
        self.daemon
            .call_detailed::<_, CreatedTask>(method::DAEMON_TASK_BROWSER_START, Some(params))
            .await
            .map(|created| created.task_id)
    }

    /// 镜像进度。返回 `true` 表示用户已取消或删除任务，浏览器应停止写盘。
    ///
    /// # Errors
    /// daemon 不可用。
    pub async fn progress(
        &self,
        params: DaemonBrowserDownloadProgressParams,
    ) -> Result<bool, RpcErrorObject> {
        self.daemon
            .call_detailed::<_, DaemonBrowserDownloadProgressResult>(
                method::DAEMON_TASK_BROWSER_PROGRESS,
                Some(params),
            )
            .await
            .map(|result| result.cancelled)
    }

    /// 写盘完成，请 daemon 归档；daemon 忙时重试。一直不成就把任务记为失败，不让它停在「下载中」。
    ///
    /// # Errors
    /// 归档失败，或任务已经不在。
    pub async fn complete(
        &self,
        params: &DaemonBrowserDownloadCompleteParams,
    ) -> Result<TaskDto, RpcErrorObject> {
        let mut attempt = 1;
        let error = loop {
            let error = match self
                .daemon
                .call_detailed::<_, TaskDto>(method::DAEMON_TASK_BROWSER_COMPLETE, Some(params))
                .await
            {
                Ok(task) => return Ok(task),
                Err(error) => error,
            };
            let busy = error.data.as_ref().is_some_and(|data| {
                data.retryable && matches!(data.code, ApplicationErrorCode::Unavailable)
            });
            if !busy {
                return Err(error);
            }
            if attempt >= ARCHIVE_ATTEMPTS {
                break error;
            }
            attempt += 1;
            tokio::time::sleep(ARCHIVE_RETRY_DELAY).await;
        };
        // 归档若其实已在进行，daemon 会忽略这次失败通知。
        let failed = DaemonBrowserDownloadFailParams {
            task_id: params.task_id.clone(),
            error: error.message.clone(),
            cancelled: false,
        };
        if let Err(mark) = self.fail(failed).await {
            tracing::warn!(error = %mark.message, "mark unarchived browser download failed");
        }
        Err(error)
    }

    /// 写盘中断；`cancelled` 时连任务记录一起删除，不发失败通知。
    ///
    /// # Errors
    /// daemon 不可用。
    pub async fn fail(
        &self,
        params: DaemonBrowserDownloadFailParams,
    ) -> Result<(), RpcErrorObject> {
        self.daemon
            .call_detailed::<_, Value>(method::DAEMON_TASK_BROWSER_FAIL, Some(params))
            .await
            .map(|_| ())
    }
}
