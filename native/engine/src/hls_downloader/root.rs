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
    pub(super) playlist: Result<FetchedPlaylist, DownloadError>,
    pub(super) spec: Arc<DownloadSpec>,
    name: Option<String>,
}

// 启动序幕若已为定名获取根清单，连同失败结果一起交接，避免重放一次性 URL。
pub(crate) enum RootRequest<'a> {
    Fetch(Option<&'a Arc<ActiveRequestIdentity>>),
    Prepared {
        elapsed: Duration,
        root: Box<PreparedRoot>,
        replacing: bool,
    },
}

impl RootRequest<'_> {
    // 新地址尚未确认，先按原任务的请求身份取一次根响应。文件分支把已读前缀一并交给 HTTP。
    pub(crate) async fn replacement(
        p: &mut DownloadParams,
        identity: Option<&Arc<ActiveRequestIdentity>>,
    ) -> Result<Option<Self>, DownloadError> {
        let started = Instant::now();
        let (spec, response) = request_root(p, identity, inspect_replacement).await;
        match response? {
            Replacement::Playlist(response) => {
                let mut root = prepared(p, spec, response);
                root.playlist = Ok(root.playlist.map_err(super::reject_not_hls)?);
                Ok(Some(Self::Prepared {
                    elapsed: started.elapsed(),
                    root,
                    replacing: true,
                }))
            }
            Replacement::File(resp, prefix) => {
                // HTTP 接管会清理两轨断点和旧前缀。仅允许全新任务或明确的点播断点。
                for key in [
                    format!("hls_resume_{}", p.task_id),
                    super::audio_resume_key(&p.task_id),
                ] {
                    let raw = p.db.get_config(&key).await?;
                    let checkpoint = super::live_resume::Checkpoint::parse(raw.as_deref())?;
                    if checkpoint.is_recording(false)? {
                        return Err(super::live_resume::conflict());
                    }
                }
                p.spec = (*spec.current()).clone();
                p.sync_request_mirrors();
                p.preprobed = Some(Ok(crate::downloader::inspected_file(
                    &p.url, &p.spec, *resp, prefix,
                )));
                Ok(None)
            }
        }
    }

    pub(crate) async fn prepare_name(&mut self, p: &mut DownloadParams) -> Option<&str> {
        if let Self::Fetch(identity) = self {
            let started = Instant::now();
            let root = prepare_root(p, *identity).await;
            *self = Self::Prepared {
                elapsed: started.elapsed(),
                root,
                replacing: false,
            };
        }
        match self {
            Self::Prepared { root, .. } => root.name.as_deref(),
            _ => None,
        }
    }

    pub(super) fn is_replacement(&self) -> bool {
        matches!(
            self,
            Self::Prepared {
                replacing: true,
                ..
            }
        )
    }

    pub(super) async fn resolve(self, p: &mut DownloadParams) -> (Duration, Box<PreparedRoot>) {
        // 只累加提前获取根清单的耗时，排除冲突询问和检查 ffmpeg 的等待时间。
        match self {
            Self::Fetch(identity) => (Duration::ZERO, prepare_root(p, identity).await),
            Self::Prepared { elapsed, root, .. } => (elapsed, root),
        }
    }
}

async fn prepare_root(
    p: &mut DownloadParams,
    active_identity: Option<&Arc<ActiveRequestIdentity>>,
) -> Box<PreparedRoot> {
    let (spec, response) = request_root(p, active_identity, super::read_small).await;
    match response {
        Ok(response) => prepared(p, spec, response),
        Err(error) => Box::new(PreparedRoot {
            spec,
            playlist: Err(error),
            name: None,
        }),
    }
}

async fn request_root<T, F>(
    p: &mut DownloadParams,
    active_identity: Option<&Arc<ActiveRequestIdentity>>,
    read: fn(reqwest::Response) -> F,
) -> (Arc<DownloadSpec>, Result<T, DownloadError>)
where
    F: Future<Output = Result<T, DownloadError>>,
{
    let mut spec = DownloadSpec::for_hls(p.spec.clone())
        .with_refresher(Refresher::for_params(p, ProtocolKind::Hls))
        .with_active_identity(active_identity);
    let result = match fetch_root(p, &spec, read).await {
        Err(error) if root_playlist_forbidden(&error, &p.url) => {
            log_info!(
                "[hls-download] task {} root playlist 403 over HTTP/1.1, retrying with HTTP/2",
                p.task_id
            );
            if let Err(build_error) = use_http2_transport(p).await {
                crate::logger::report_error("hls-download", "build HTTP/2 client", &build_error);
                return (Arc::new(spec), Err(error));
            }
            spec.update_transport(&p.spec);
            fetch_root(p, &spec, read).await
        }
        outcome => outcome,
    };
    (Arc::new(spec), result)
}

async fn fetch_root<T, F>(
    p: &DownloadParams,
    spec: &DownloadSpec,
    read: fn(reqwest::Response) -> F,
) -> Result<T, DownloadError>
where
    F: Future<Output = Result<T, DownloadError>>,
{
    let ctx = HlsRequestCtx {
        spec,
        header_origin_url: &p.url,
    };
    ctx.fetch(&p.client, &p.url, &p.cancel_token, read)
        .await
        .map_err(RequestFailure::into_error)
}

fn prepared(
    p: &DownloadParams,
    spec: Arc<DownloadSpec>,
    response: super::SmallResponse,
) -> Box<PreparedRoot> {
    let playlist = response.playlist();
    let name = (playlist.is_ok() && p.file_name.is_empty()).then(|| {
        crate::naming::extract_filename(&response.headers, &p.url, &response.final_url).name
    });
    Box::new(PreparedRoot {
        playlist,
        spec,
        name,
    })
}

enum Replacement {
    Playlist(super::SmallResponse),
    File(Box<reqwest::Response>, bytes::Bytes),
}

// 只有识别出清单头才收集完整正文。普通文件最多预读一个嗅探窗口及其最后一个网络块。
async fn inspect_replacement(mut resp: reqwest::Response) -> Result<Replacement, DownloadError> {
    const PREFIX: usize = 4096;
    let invalid = || {
        DownloadError::Other(
            "replacement URL did not return an HLS playlist or a recognizable file".into(),
        )
    };
    if resp.status() != reqwest::StatusCode::OK
        || resp.headers().contains_key(reqwest::header::CONTENT_RANGE)
        || crate::http_resume::detect_content_encoding(resp.headers()).is_some()
    {
        return Err(invalid());
    }

    let mut bytes = bytes::BytesMut::new();
    let mut playlist = false;
    while let Some(chunk) = resp.chunk().await? {
        super::append_small_chunk(&mut bytes, &chunk)?;
        if playlist {
            continue;
        }
        if super::trim_playlist_prefix(&bytes).starts_with(b"#EXTM3U") {
            playlist = true;
        } else if crate::naming::sniff_extension(&bytes).is_some() {
            return Ok(Replacement::File(Box::new(resp), bytes.freeze()));
        } else if bytes.len() >= PREFIX {
            return Err(invalid());
        }
    }
    // m3u8_rs 也接受普通电台歌单。与捕获端一致，要求主清单或媒体清单的标识，
    // 之后仍由同一个播放列表解析器验证变体和分片。
    let has_hls_tag = |line: &[u8]| {
        let line = line.trim_ascii();
        line == b"#EXT-X-ENDLIST"
            || line.starts_with(b"#EXT-X-STREAM-INF:")
            || line.starts_with(b"#EXT-X-TARGETDURATION:")
            || line.starts_with(b"#EXT-X-MEDIA-SEQUENCE:")
            || line.starts_with(b"#EXT-X-VERSION:")
    };
    if !playlist || !bytes.as_ref().split(|b| *b == b'\n').any(has_hls_tag) {
        return Err(invalid());
    }
    Ok(Replacement::Playlist(super::SmallResponse::new(
        &mut resp,
        bytes.freeze(),
    )))
}
