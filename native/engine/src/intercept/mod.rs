//! 插件拦截平面：任务运行期的各阶段（请求准备、探测后、凭据刷新、画质 / Period
//! 选择、分片过滤、完成前处理、失败后）把引擎掌握的任务信息交给插件读取与改写。
//!
//! 本模块与插件运行时解耦：引擎只经 [`TaskInterceptor`] 调用，未启用插件或
//! 无匹配插件时使用 [`NoopInterceptor`]，各阶段零调用、不构建任何上下文。

pub mod ctx;
pub mod drive;
pub mod patch;
pub mod refresh;

use crate::intercept_port::FileScope;
use crate::intercept_port::InterceptAbort;
use crate::intercept_port::InterceptStage;
use crate::intercept_port::InterceptorEntry;
use crate::intercept_port::TaskEgressView;
use crate::intercept_port::TaskInterceptor;
use crate::url_kind::ProtocolKind;
use crate::url_kind::protocol_kind_for_source;
use std::sync::Arc;

use crate::db::Db;
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::job::DownloadParams;
use crate::logger::log_error;

pub use ctx::{SegmentItem, TaskCtx};
pub use patch::{PatchOutcome, RequestPatch, RequestTarget, apply_request_patch};
pub use refresh::Refresher;

/// 与 `do_start_task` 的协议分派同优先级：FTP → HLS → DASH（含音视频轨对）→ HTTP。
pub fn protocol_kind(url: &str, has_audio_track: bool) -> ProtocolKind {
    protocol_kind_for_source(url, has_audio_track, false)
}

/// 把任务当前出口同步给拦截器（无拦截插件时零开销）。下载出口每次被改写后调用。
pub fn sync_egress(p: &DownloadParams) {
    if !p.interceptor.entries().is_empty() {
        p.interceptor.set_egress(TaskEgressView::of(p));
    }
}

/// 无插件参与时的拦截器：所有阶段零调用。
pub struct NoopInterceptor;

#[async_trait::async_trait]
impl TaskInterceptor for NoopInterceptor {
    fn entries(&self) -> &[InterceptorEntry] {
        &[]
    }

    fn source_url(&self) -> &str {
        ""
    }

    async fn call(
        &self,
        _identity: &str,
        _stage: InterceptStage,
        _arg_json: String,
        _file_root: Option<FileScope>,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// 共享的 [`NoopInterceptor`] 实例。
pub fn noop() -> Arc<dyn TaskInterceptor> {
    Arc::new(NoopInterceptor)
}

/// 是否有插件声明了 `stage`——调用方据此决定是否构建上下文。
pub fn wants(ic: &dyn TaskInterceptor, stage: InterceptStage) -> bool {
    ic.entries().iter().any(|e| e.stages.contains(&stage))
}

/// 按连接上限截断并发数：`cap > 0` 时 `min(n, cap)` 且至少 1，否则原值。
pub fn cap_connections(n: usize, cap: i32) -> usize {
    if cap > 0 {
        n.min(cap as usize).max(1)
    } else {
        n
    }
}

impl From<InterceptAbort> for DownloadError {
    fn from(abort: InterceptAbort) -> Self {
        DownloadError::PluginAbort(abort.to_string())
    }
}

/// 写入任务活动（kind = `plugin`）。只记录字段名与文件名，绝不记录请求头值、
/// Cookie 或请求体。
#[derive(Clone)]
pub struct ActivityNotes {
    db: Db,
    sink: Arc<dyn EventSink>,
    task_id: String,
}

impl ActivityNotes {
    pub fn of(p: &DownloadParams) -> Self {
        Self::new(p.db.clone(), p.sink.clone(), p.task_id.clone())
    }

    pub fn new(db: Db, sink: Arc<dyn EventSink>, task_id: String) -> Self {
        Self { db, sink, task_id }
    }

    pub async fn add(&self, message: String) {
        if let Err(e) = crate::task_activity::record(
            &self.db,
            self.sink.as_ref(),
            &self.task_id,
            "plugin",
            message,
            None,
        )
        .await
        {
            log_error!("[task-activity] failed to persist plugin note: {e}");
        }
    }
}

impl TaskEgressView {
    /// 从下载参数的当前出口派生（规则改道 / PAC / 探测竞速改写 `proxy_config` 后重取）。
    pub fn of(p: &DownloadParams) -> Self {
        let rule_decided = p
            .spec
            .egress
            .as_ref()
            .is_some_and(|router| router.base_rule().is_some());
        Self {
            proxy: p.proxy_config.clone(),
            explicit: p.proxy_config.mode != crate::proxy_config::ProxyMode::None
                || !p.run_meta.proxy_url.is_empty()
                || rule_decided,
            rules: p
                .spec
                .egress
                .as_ref()
                .map(|router| Arc::clone(router.rules())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intercept_port::STAGE_NAMES;

    #[test]
    fn stage_names_round_trip() {
        for name in STAGE_NAMES {
            let stage = InterceptStage::parse(name).map(InterceptStage::as_str);
            assert_eq!(stage, Some(name));
        }
        assert_eq!(InterceptStage::parse("retry"), None);
    }

    #[test]
    fn protocol_kind_follows_dispatch_priority() {
        assert_eq!(
            protocol_kind("ftp://example.com/a.m3u8", false),
            ProtocolKind::Ftp
        );
        assert_eq!(
            protocol_kind("https://example.com/a.m3u8", true),
            ProtocolKind::Hls
        );
        assert_eq!(
            protocol_kind("https://example.com/a.mpd", false),
            ProtocolKind::Dash
        );
        assert_eq!(
            protocol_kind("https://example.com/v.mp4", true),
            ProtocolKind::Dash
        );
        assert_eq!(
            protocol_kind("https://example.com/v.mp4", false),
            ProtocolKind::Http
        );
    }

    #[test]
    fn cap_connections_bounds_only_when_positive() {
        assert_eq!(cap_connections(8, 2), 2);
        assert_eq!(cap_connections(8, 0), 8);
        assert_eq!(cap_connections(0, 3), 1);
    }
}
