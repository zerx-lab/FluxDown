//! Single GET, single response. A batch starts with a complete sample and can
//! settle after stop; neither partial tags nor future requests can extend it.
use std::time::Duration;

use bytes::Bytes;
use reqwest::{Method, Response, StatusCode};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use super::{DownloadError, DownloadParams, Progress, Track, parser::Parser};
use crate::http_exchange::build_request;
use crate::http_resume::{detect_content_encoding, unsupported_content_encoding};

const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const BATCH_BYTES: usize = 1024 * 1024;
const BATCH_TIME: Duration = Duration::from_secs(1);
const SAMPLE_TIME: Duration = Duration::from_millis(200);

async fn connect(p: &DownloadParams) -> Result<Response, DownloadError> {
    let request = build_request(&p.client, &p.url, Method::GET, &p.spec);
    let response = tokio::select! {
        biased;
        () = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        result = timeout(HEADER_TIMEOUT, request.send()) => {
            result.map_err(|_| DownloadError::Other("HTTP-FLV response header timeout".into()))?
                .map_err(|error| match error {
                    // The redirect layer includes the complete signed source or
                    // Location in its diagnostic. Never persist either URL.
                    DownloadError::Other(_) => {
                        DownloadError::Other("HTTP-FLV request or redirect rejected".into())
                    }
                    other => other,
                })?
        }
    };
    if response.status() != StatusCode::OK {
        return Err(DownloadError::Other(format!(
            "HTTP-FLV status {}",
            response.status()
        )));
    }
    if response
        .headers()
        .contains_key(reqwest::header::CONTENT_RANGE)
        || detect_content_encoding(response.headers()).is_some()
        || unsupported_content_encoding(response.headers()).is_some()
    {
        return Err(DownloadError::Other(
            "HTTP-FLV requires a full, unencoded stream".into(),
        ));
    }
    Ok(response)
}

struct Reader {
    response: Response,
    parser: Parser,
    chunk: Bytes,
    unpaid: u64,
    read_deadline: Option<Instant>,
    sample_at: Instant,
}

enum Event {
    CompleteTag,
    Flush,
    Eof,
}

impl Reader {
    // All state survives a sample/flush interrupt, including partial token grants.
    async fn next_tag(
        &mut self,
        p: &DownloadParams,
        progress: &mut Progress,
    ) -> Result<Event, DownloadError> {
        loop {
            if self.chunk.is_empty() {
                let deadline = *self
                    .read_deadline
                    .get_or_insert_with(|| Instant::now() + IDLE_TIMEOUT);
                let Some(chunk) = timeout_at(deadline, self.response.chunk())
                    .await
                    .map_err(|_| DownloadError::Other("HTTP-FLV read timeout".into()))??
                else {
                    self.parser.finish()?;
                    return Ok(Event::Eof);
                };
                if chunk.is_empty() {
                    continue;
                }
                self.read_deadline = None;
                self.unpaid = chunk.len() as u64;
                progress.received = progress.received.saturating_add(chunk.len() as i64);
                self.chunk = chunk;
            }
            while self.unpaid != 0 {
                self.unpaid -= p.speed_limiter.consume(self.unpaid).await;
            }
            if self.parser.advance(&mut self.chunk)? {
                return Ok(Event::CompleteTag);
            }
        }
    }

    async fn event(
        &mut self,
        p: &DownloadParams,
        progress: &mut Progress,
        flush: Option<Instant>,
    ) -> Result<Event, DownloadError> {
        loop {
            if p.cancel_token.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            if flush.is_some_and(|at| Instant::now() >= at) {
                return Ok(Event::Flush);
            }
            let sample_at = self.sample_at;
            tokio::select! {
                biased;
                () = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                () = sleep_until(flush.unwrap_or_else(Instant::now)), if flush.is_some() => return Ok(Event::Flush),
                () = sleep_until(sample_at) => {
                    progress.sample(p, true, None).await;
                    self.sample_at = Instant::now() + SAMPLE_TIME;
                }
                result = self.next_tag(p, progress) => return result,
            }
        }
    }
}

pub(super) async fn record(
    p: &DownloadParams,
    track: &mut Track,
    progress: &mut Progress,
) -> Result<(), DownloadError> {
    let response = connect(p).await?;
    let mut reader = Reader {
        response,
        parser: Parser::default(),
        chunk: Bytes::new(),
        unpaid: 0,
        read_deadline: None,
        sample_at: Instant::now(),
    };
    while let Event::CompleteTag = reader.event(p, progress, None).await? {
        let batch = track.batch()?;
        let deadline = Instant::now() + BATCH_TIME;
        let end = loop {
            if reader.parser.ready().len() >= BATCH_BYTES {
                break Ok(Event::Flush);
            }
            match reader.event(p, progress, Some(deadline)).await {
                Ok(Event::CompleteTag) => continue,
                end => break end,
            }
        };
        // Persist the complete prefix even on a framing error or a broken
        // connection. Surface the error, never silently publish that prefix.
        let media = reader.parser.ready();
        let next = progress.written as u64 + media.len() as u64;
        batch.append(next, &[], media).await?;
        progress.written = track.bytes();
        reader.parser.committed();
        if matches!(end?, Event::Eof) {
            break;
        }
    }
    Ok(())
}
