use super::{Snapshot, invalid};
use crate::dash_downloader::{
    DashRequest, DashSegment, DownloadError, DownloadParams, DownloadSpec, MAX_RETRIES,
    ProgressUpdate, RETRY_BASE_DELAY, SEGMENT_IDLE_TIMEOUT, SMALL_REQUEST_TIMEOUT, SendFailure,
    TaskRuntime, parse_byte_range, request_ctx,
};
use crate::downloader;
use futures_util::StreamExt;
use std::time::{Duration, Instant};

const MANIFEST_LIMIT: usize = 16 * 1024 * 1024;
const UNIT_LIMIT: usize = 128 * 1024 * 1024;
type ManifestParser = fn(&[u8]) -> Result<dash_mpd::MPD, DownloadError>;

fn explicit_refusal(error: &DownloadError) -> bool {
    use reqwest::StatusCode as Status;
    matches!(error, DownloadError::Request(error) if matches!(
        error.status(),
        Some(Status::UNAUTHORIZED | Status::FORBIDDEN | Status::NOT_FOUND | Status::GONE)
    ))
}

fn is_error_document(value: &reqwest::header::HeaderValue) -> bool {
    let mime = value
        .as_bytes()
        .split(|&byte| byte == b';')
        .next()
        .unwrap_or_default()
        .trim_ascii();
    mime.eq_ignore_ascii_case(b"text/html")
        || mime.eq_ignore_ascii_case(b"application/xhtml+xml")
        || mime.eq_ignore_ascii_case(b"application/json")
        || mime.eq_ignore_ascii_case(b"text/json")
        || mime
            .last_chunk::<5>()
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b"+json"))
}

pub(super) struct Meter {
    committed: i64,
    received: i64,
    last: Instant,
}

impl Meter {
    pub(super) fn new(committed: i64) -> Self {
        Self {
            committed,
            received: 0,
            last: Instant::now(),
        }
    }

    pub(super) async fn progress(
        &mut self,
        p: &DownloadParams,
        active: bool,
        name: Option<&str>,
        preparing: bool,
    ) -> Result<(), DownloadError> {
        let update = ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: self.committed,
            total_bytes: if preparing { self.committed } else { 0 },
            status: if preparing { 5 } else { 1 },
            transfer_bytes: Some(self.received),
            end_transfer_measurement: preparing,
            download_baseline: if preparing {
                None
            } else {
                name.map(|_| self.committed)
            },
            file_name: name.unwrap_or_default().to_owned(),
            runtime: Some(TaskRuntime {
                task_id: p.task_id.clone(),
                recording: (!preparing).then_some("dash"),
                sampled_at_ms: chrono::Utc::now().timestamp_millis(),
                sample_sequence: crate::transfer_activity::next_sample_sequence(),
                active_transfers: Some(u32::from(active)),
                parallelism_limit: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        };
        self.last = Instant::now();
        p.progress_tx
            .send(update)
            .await
            .map_err(|_| invalid("progress receiver closed"))
    }

    pub(super) async fn commit(
        &mut self,
        p: &DownloadParams,
        added: usize,
    ) -> Result<(), DownloadError> {
        self.committed = self
            .committed
            .checked_add(added as i64)
            .ok_or_else(|| invalid("size overflow"))?;
        p.db.update_task_progress(&p.task_id, self.committed)
            .await?;
        self.progress(p, false, None, false).await
    }

    pub(super) async fn refresh(
        &mut self,
        p: &DownloadParams,
        spec: &DownloadSpec,
        url: &str,
    ) -> Result<Snapshot, DownloadError> {
        let (base, raw, mpd) = self
            .fetch(p, spec, url, None, Some(super::parse_manifest))
            .await?;
        let mpd = mpd.ok_or_else(|| invalid("missing parsed manifest"))?;
        Ok((mpd, base, raw.into()))
    }

    pub(super) async fn segment(
        &mut self,
        p: &DownloadParams,
        spec: &DownloadSpec,
        segment: &DashSegment,
    ) -> Result<Vec<u8>, DownloadError> {
        let (_, data, _) = self
            .fetch(p, spec, segment.fetch_url(), segment.range.as_deref(), None)
            .await?;
        Ok(data)
    }

    async fn fetch(
        &mut self,
        p: &DownloadParams,
        spec: &DownloadSpec,
        url: &str,
        range: Option<&str>,
        parse: Option<ManifestParser>,
    ) -> Result<(String, Vec<u8>, Option<dash_mpd::MPD>), DownloadError> {
        let manifest = parse.is_some();
        if !url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
            return Err(invalid("non-HTTP request"));
        }
        let ctx = request_ctx(p, spec, &p.url);
        let mut retries = 0;
        let mut only_refusals = true;
        loop {
            if p.cancel_token.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            let kind = if manifest {
                DashRequest::Manifest
            } else {
                DashRequest::Segment
            };
            let result = match ctx.send(kind, url, range).await {
                Ok(resp) => {
                    let base = if manifest {
                        resp.url().to_string()
                    } else {
                        String::new()
                    };
                    let body = self.body(p, resp, range, manifest);
                    let data = if manifest {
                        tokio::time::timeout(SMALL_REQUEST_TIMEOUT, body)
                            .await
                            .unwrap_or_else(|_| {
                                Err(SendFailure::Transient(invalid("manifest timeout")))
                            })
                    } else {
                        body.await
                    };
                    data.and_then(|data| {
                        // A gateway can return a 200 HTML response or truncated
                        // XML. Validate inside the same bounded retry loop.
                        let mpd = parse
                            .map(|parse| parse(&data))
                            .transpose()
                            .map_err(SendFailure::Transient)?;
                        Ok((base, data, mpd))
                    })
                }
                Err(SendFailure::Refused(error)) if manifest => {
                    Err(SendFailure::Transient(error.into()))
                }
                Err(err) => Err(err),
            };
            match result {
                Ok(output) => return Ok(output),
                Err(SendFailure::Transient(error)) if retries < MAX_RETRIES => {
                    only_refusals &= explicit_refusal(&error);
                    retries += 1;
                    tokio::select! {
                        _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                        _ = tokio::time::sleep(RETRY_BASE_DELAY * retries) => {}
                    }
                }
                Err(error) => {
                    // Both request and status errors may carry a signed URL.
                    let error = error.into_error();
                    // A refusal mixed with network/parse/server failures is
                    // not confirmation that a recording has gone away.
                    if manifest
                        && explicit_refusal(&error)
                        && (!only_refusals || retries < MAX_RETRIES)
                    {
                        return Err(invalid(
                            "manifest request repeatedly failed with mixed responses",
                        ));
                    }
                    return Err(match error {
                        DownloadError::Request(err) => DownloadError::Request(err.without_url()),
                        other => other,
                    });
                }
            }
        }
    }

    async fn body(
        &mut self,
        p: &DownloadParams,
        resp: reqwest::Response,
        range: Option<&str>,
        manifest: bool,
    ) -> Result<Vec<u8>, SendFailure> {
        use SendFailure::{Abort, Transient};
        let resp = resp
            .error_for_status()
            .map_err(|error| Transient(error.into()))?;
        if !manifest
            && resp
                .headers()
                .get_all(reqwest::header::CONTENT_TYPE)
                .iter()
                .any(is_error_document)
        {
            return Err(Abort(invalid("expected media, received HTML or JSON")));
        }
        let encoding = crate::http_resume::detect_content_encoding(resp.headers());
        if crate::http_resume::unsupported_content_encoding(resp.headers()).is_some() {
            return Err(Abort(invalid("unsupported response encoding")));
        }
        let expected = if let Some(requested) = range {
            let actual = resp
                .headers()
                .get("content-range")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.strip_prefix("bytes "))
                .and_then(|s| s.split_once('/'))
                .map(|(r, _)| r);
            if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT
                || encoding.is_some()
                || actual != Some(requested)
            {
                return Err(Abort(invalid("incorrect initialization range")));
            }
            Some(
                parse_byte_range(requested)
                    .ok_or_else(|| Abort(invalid("invalid init range")))?
                    .length,
            )
        } else {
            if resp.status() != reqwest::StatusCode::OK {
                return Err(Abort(invalid("incomplete response")));
            }
            if encoding.is_some() {
                None
            } else {
                resp.content_length()
            }
        };
        let limit = if manifest { MANIFEST_LIMIT } else { UNIT_LIMIT };
        if expected.is_some_and(|n| n > limit as u64) {
            return Err(Abort(invalid("response too large")));
        }
        let mut data = Vec::new();
        // Strip the URL before decompression wraps stream errors in io::Error.
        let stream = resp
            .bytes_stream()
            .map(|chunk| chunk.map_err(reqwest::Error::without_url));
        let mut stream = downloader::maybe_decompress_stream(stream, encoding);
        loop {
            let chunk = tokio::select! {
                _ = p.cancel_token.cancelled() => return Err(Abort(DownloadError::Cancelled)),
                next = tokio::time::timeout(SEGMENT_IDLE_TIMEOUT, stream.next()) => next.map_err(|_| Transient(invalid("body timeout")))?,
            };
            let Some(chunk) = chunk else { break };
            let chunk = chunk.map_err(|err| Transient(err.into()))?;
            if chunk.len() > limit - data.len() {
                return Err(Abort(invalid("response too large")));
            }
            let mut remaining = chunk.len() as u64;
            while remaining > 0 {
                let allowed = tokio::select! {
                    _ = p.cancel_token.cancelled() => return Err(Abort(DownloadError::Cancelled)),
                    allowed = p.speed_limiter.consume(remaining) => allowed.min(remaining),
                };
                if allowed == 0 {
                    tokio::task::yield_now().await;
                    continue;
                }
                remaining -= allowed;
                if !manifest {
                    self.received = self.received.saturating_add(allowed as i64);
                    if self.last.elapsed() >= Duration::from_millis(200) {
                        self.progress(p, true, None, false).await.map_err(Abort)?;
                    }
                }
            }
            data.extend_from_slice(&chunk);
        }
        if data.is_empty() || expected.is_some_and(|n| n != data.len() as u64) {
            return Err(Transient(invalid("empty or truncated response")));
        }
        Ok(data)
    }
}
