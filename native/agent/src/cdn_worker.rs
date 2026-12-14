//! CDN 云端先验下发与 daemon 样本租约上传工作器。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fluxdown_protocol::{
    AgentEvent, CdnConfigApplyParams, CdnReportAckParams, CdnReportLeaseDto, DaemonEvent,
    ServiceEvent, WsServerMsg,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::cloud::{CloudApi, CloudError, daemon_flag, upload_allowed};
use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;

const CONFIG_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
/// 拉取 `/cdn/config` 失败（限频 / 网络）后的重试间隔，成功后回到 12h 周期。
const CONFIG_RETRY: Duration = Duration::from_secs(5 * 60);
const REPORT_INTERVAL: Duration = Duration::from_secs(30 * 60);
const REPORT_BATCH_GAP: Duration = Duration::from_millis(1_200);
const COMPLETION_DELAY: Duration = Duration::from_secs(10);
const REPORT_BATCH_SIZE: usize = 64;

pub struct CdnWorker {
    cloud: CloudApi,
    daemon: DaemonClient,
    events: AgentEventHub,
}

impl CdnWorker {
    #[must_use]
    pub fn new(cloud: CloudApi, daemon: DaemonClient, events: AgentEventHub) -> Self {
        Self {
            cloud,
            daemon,
            events,
        }
    }

    pub async fn run(self, cancel: CancellationToken) {
        let mut config_tick = tokio::time::interval(CONFIG_INTERVAL);
        let mut report_tick = tokio::time::interval(REPORT_INTERVAL);
        let (mut events, _) = self.events.subscribe_and_snapshot();
        let completion_upload_pending = Arc::new(AtomicBool::new(false));
        // 延迟上报挂在本循环名下：返回前收回，不让游离任务继续持有云端客户端与状态存储
        // （嵌入式宿主关停后要靠它释放 agent 数据目录锁）。
        let mut completion_uploads = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = config_tick.tick() => {
                    if let Err(error) = self.refresh_config().await {
                        trace_cloud_error("CDN config refresh", &error);
                        config_tick.reset_after(CONFIG_RETRY);
                    }
                }
                _ = report_tick.tick() => {
                    if let Err(error) = self.upload_reports().await {
                        trace_cloud_error("CDN report upload", &error);
                    }
                }
                event = events.recv() => {
                    if let Ok(frame) = event
                        && is_task_completion(&frame.event)
                        && !completion_upload_pending.swap(true, Ordering::AcqRel)
                    {
                        // 多个任务连续完成合并为一次延迟上报，避免重复领取同一租约。
                        let worker = self.clone();
                        let trigger_cancel = cancel.clone();
                        let pending = Arc::clone(&completion_upload_pending);
                        completion_uploads.spawn(async move {
                            tokio::select! {
                                _ = trigger_cancel.cancelled() => {}
                                _ = tokio::time::sleep(COMPLETION_DELAY) => {
                                    if let Err(error) = worker.upload_reports().await {
                                        trace_cloud_error("completion CDN report upload", &error);
                                    }
                                }
                            }
                            pending.store(false, Ordering::Release);
                        });
                    }
                }
                Some(joined) = completion_uploads.join_next(), if !completion_uploads.is_empty() => {
                    log_completion_upload_panic(joined);
                }
            }
        }
        // 取消已送达：等待中的触发随即结束，进行中的上报照常收尾（与主循环里的上报一致）。
        while let Some(joined) = completion_uploads.join_next().await {
            log_completion_upload_panic(joined);
        }
    }

    async fn refresh_config(&self) -> Result<(), WorkerError> {
        let config = self.cloud.cdn_config().await?;
        let mut values = BTreeMap::new();
        if let Some(resolvers) = config.get("resolvers") {
            values.insert(
                "cdn_resolver_endpoints".to_owned(),
                serde_json::to_string(resolvers)?,
            );
        }
        if let Some(subnets) = config
            .get("ecs_subnets")
            .or_else(|| config.get("ecsSubnets"))
        {
            values.insert(
                "cdn_ecs_subnets".to_owned(),
                serde_json::to_string(subnets)?,
            );
        }
        if let Some(hints) = config.get("hints_base").or_else(|| config.get("hintsBase")) {
            values.insert(
                "cdn_hints_base".to_owned(),
                hints
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| hints.to_string()),
            );
        }
        if values.is_empty() {
            return Ok(());
        }
        let _: Value = self
            .daemon
            .call(
                fluxdown_protocol::method::DAEMON_CDN_CONFIG_APPLY,
                Some(CdnConfigApplyParams { values }),
            )
            .await
            .map_err(WorkerError::Daemon)?;
        Ok(())
    }

    async fn can_upload(&self) -> bool {
        let authenticated = self.cloud.is_authenticated().await;
        upload_allowed(
            daemon_flag(&self.events, "cdn_crowd_enabled"),
            authenticated,
        )
    }

    async fn upload_reports(&self) -> Result<(), WorkerError> {
        // 云端上报接口需要登录；未登录时不触达 daemon（避免空闲周期性读库）。
        if !self.can_upload().await {
            return Ok(());
        }
        let lease: Option<CdnReportLeaseDto> = self
            .daemon
            .call::<Value, Option<CdnReportLeaseDto>>(
                fluxdown_protocol::method::DAEMON_CDN_REPORTS_PEEK,
                None,
            )
            .await
            .map_err(WorkerError::Daemon)?;
        let Some(lease) = lease else {
            return Ok(());
        };
        for (index, batch) in lease.samples.chunks(REPORT_BATCH_SIZE).enumerate() {
            if index > 0 {
                tokio::time::sleep(REPORT_BATCH_GAP).await;
            }
            // 领取租约或批间等待期间可能已撤销授权。
            if !self.can_upload().await {
                return Ok(());
            }
            self.cloud.cdn_report(&json!({ "samples": batch })).await?;
        }
        let _: Value = self
            .daemon
            .call(
                fluxdown_protocol::method::DAEMON_CDN_REPORTS_ACK,
                Some(CdnReportAckParams {
                    batch_id: lease.batch_id,
                }),
            )
            .await
            .map_err(WorkerError::Daemon)?;
        Ok(())
    }
}

impl Clone for CdnWorker {
    fn clone(&self) -> Self {
        Self {
            cloud: self.cloud.clone(),
            daemon: self.daemon.clone(),
            events: self.events.clone(),
        }
    }
}

/// 只有真正的完成迁移才触发上报：做种中的任务每个评估周期都会发 `status=3` 进度帧
/// （`seeding_status=1`），不能当作完成。
fn is_task_completion(event: &ServiceEvent) -> bool {
    matches!(
        event,
        ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
            WsServerMsg::TaskProgress {
                status: 3,
                seeding_status: 0,
                ..
            }
        )))
    )
}

fn trace_cloud_error(context: &str, error: &WorkerError) {
    match error {
        WorkerError::Cloud(error) if error.status == Some(401) => {
            tracing::debug!(%context, "CDN worker skipped without cloud login");
        }
        _ => tracing::warn!(%context, error = %error, "CDN worker failed"),
    }
}

fn log_completion_upload_panic(joined: Result<(), tokio::task::JoinError>) {
    if let Err(error) = joined {
        tracing::error!(error = %error, "completion CDN report upload task panicked");
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Cloud(#[from] CloudError),
    #[error("daemon CDN RPC failed: {0:?}")]
    Daemon(fluxdown_protocol::RpcErrorData),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{AgentEvent, DaemonEvent, ServiceEvent, WsServerMsg};

    use super::is_task_completion;

    fn progress(status: i32, seeding_status: i32) -> ServiceEvent {
        ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
            WsServerMsg::TaskProgress {
                task_id: "t".to_owned(),
                status,
                downloaded_bytes: 0,
                total_bytes: 0,
                speed: 0,
                upload_speed: 0,
                file_name: String::new(),
                save_dir: String::new(),
                url: String::new(),
                error_message: String::new(),
                uploaded_bytes: 0,
                seeding_status,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            },
        )))
    }

    #[test]
    fn seeding_progress_frames_are_not_completions() {
        assert!(is_task_completion(&progress(3, 0)));
        assert!(!is_task_completion(&progress(3, 1)));
        assert!(!is_task_completion(&progress(1, 0)));
    }
}
