use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{
    ActiveRequestIdentity, DownloadError, DownloadParams, DownloadSpec, FetchedPlaylist,
    HlsRequestCtx, ProtocolKind, Refresher, RequestFailure, root_playlist_forbidden,
    use_http2_transport,
};
use crate::logger::log_info;

// 只保留当前任务的根清单和请求身份。子清单、密钥及直播刷新不参与命名。
pub(crate) struct PreparedRoot {
    pub(super) playlist: FetchedPlaylist,
    pub(super) spec: Arc<DownloadSpec>,
    name: Option<String>,
}

// 启动序幕若已为定名获取根清单，连同失败结果一起交接，避免重放一次性 URL。
pub(crate) enum RootRequest<'a> {
    Fetch(Option<&'a Arc<ActiveRequestIdentity>>),
    Prepared {
        elapsed: Duration,
        result: Result<Box<PreparedRoot>, DownloadError>,
    },
}

impl RootRequest<'_> {
    pub(crate) async fn prepare_name(&mut self, p: &mut DownloadParams) -> Option<&str> {
        if let Self::Fetch(identity) = self {
            let started = Instant::now();
            let result = prepare_root(p, *identity).await;
            *self = Self::Prepared {
                elapsed: started.elapsed(),
                result,
            };
        }
        match self {
            Self::Prepared {
                result: Ok(root), ..
            } => root.name.as_deref(),
            _ => None,
        }
    }

    pub(super) async fn resolve(
        self,
        p: &mut DownloadParams,
    ) -> (Duration, Result<Box<PreparedRoot>, DownloadError>) {
        // 只累加提前获取根清单的耗时，排除冲突询问和检查 ffmpeg 的等待时间。
        match self {
            Self::Fetch(identity) => (Duration::ZERO, prepare_root(p, identity).await),
            Self::Prepared { elapsed, result } => (elapsed, result),
        }
    }
}

async fn prepare_root(
    p: &mut DownloadParams,
    active_identity: Option<&Arc<ActiveRequestIdentity>>,
) -> Result<Box<PreparedRoot>, DownloadError> {
    match fetch_root(p, active_identity).await {
        Err(error) if root_playlist_forbidden(&error, &p.url) => {
            log_info!(
                "[hls-download] task {} root playlist 403 over HTTP/1.1, retrying with HTTP/2",
                p.task_id
            );
            if let Err(build_error) = use_http2_transport(p).await {
                crate::logger::report_error("hls-download", "build HTTP/2 client", &build_error);
                return Err(error);
            }
            fetch_root(p, active_identity).await
        }
        outcome => outcome,
    }
}

async fn fetch_root(
    p: &DownloadParams,
    active_identity: Option<&Arc<ActiveRequestIdentity>>,
) -> Result<Box<PreparedRoot>, DownloadError> {
    let spec = Arc::new(
        DownloadSpec::new(p.spec.clone())
            .with_refresher(Refresher::for_params(p, ProtocolKind::Hls))
            .with_active_identity(active_identity),
    );
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: &p.url,
    };
    let response = ctx
        .fetch_small(&p.client, &p.url, &p.cancel_token)
        .await
        .map_err(RequestFailure::into_error)?;
    let playlist = response.playlist()?;
    let name = p.file_name.is_empty().then(|| {
        crate::naming::extract_filename(&response.headers, &p.url, &response.final_url).name
    });
    Ok(Box::new(PreparedRoot {
        playlist,
        spec,
        name,
    }))
}
