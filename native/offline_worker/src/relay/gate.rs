//! 内容匹配的指令门：文件登记之后、取正文之前，按服务端的文件指令等待 / 取样 / 放弃。
//!
//! 服务端对刚登记的 HTTP 文件可能回 `sample`（带挑战：若干 `[偏移, 长度]` 区间）：节点用同一请求上下文
//! 发 `Range`（有校验器时带 `If-Range`）读这些区间、逐区间算 sha256，**立即**用 `progress` 回报；服务端拿它与
//! 候选对象的同区间比对，命中就 `skip`（不取、不上传、不进 `complete`），否则放行（`go`）。
//! 节点拿不到对象字节，取样哈希只能让匹配落空，不能伪造命中。
//!
//! 等待有上限（[`crate::content_match::HOLD_BUDGET`]，每任务一份）：服务端迟迟不放行就照常取。

use std::collections::HashSet;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, HeaderMap, HeaderValue, IF_RANGE, RANGE};
use sha2::{Digest, Sha256};

use super::Ctx;
use crate::fetch::{Stop, api_stop};
use crate::http_source::{ContentRange, READ_TIMEOUT, parse_content_range};
use crate::wire::{
    DirectiveAction, ProgressRequest, ProgressResponse, SampleAnswer, SampleChallenge,
};

/// 一次挑战最多的区间数（防御：服务端异常时节点不被牵着读个没完）。
const MAX_SAMPLE_RANGES: usize = 32;
/// 一次挑战读取的字节总量上限。
const MAX_SAMPLE_BYTES: u64 = 8 * 1024 * 1024;

/// 指令门的结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cleared {
    /// 没有指令（或等指令超时）：照常取。
    Go,
    /// 等过指令之后放行：探测响应已经放了一阵，不要再指望它还连着。
    Waited,
    /// 服务端说这个文件已经落定：不取、不上传、不进 `complete`。
    Skip,
}

/// 按服务端对 `ctx.idx` 的指令等待 / 取样，直到放行或 `skip`。
///
/// `ranged` = 来源支持 Range（探测得 206 且总长等于文件大小）：不支持时取样挑战回答 `ok = false`。
pub(super) async fn clear(
    ctx: &Ctx,
    size: u64,
    validator: Option<&HeaderValue>,
    ranged: bool,
) -> Result<Cleared, Stop> {
    let mut waited = false;
    let mut answered: HashSet<String> = HashSet::new();
    loop {
        let (action, challenge) = ctx.directives.action(ctx.idx);
        let proceed = if waited { Cleared::Waited } else { Cleared::Go };
        match action {
            DirectiveAction::Skip => return Ok(Cleared::Skip),
            DirectiveAction::Go => return Ok(proceed),
            DirectiveAction::Hold | DirectiveAction::Sample => {}
        }
        let remaining = ctx.directives.hold_remaining();
        if remaining.is_zero() {
            tracing::info!(task = %ctx.task_id, idx = ctx.idx, ?action, "directive wait timed out; fetching as usual");
            return Ok(Cleared::Waited);
        }
        waited = true;
        if action == DirectiveAction::Sample
            && let Some(challenge) = challenge
            && answered.insert(challenge.nonce.clone())
        {
            let answer = tokio::select! {
                answer = answer_challenge(ctx, &challenge, size, validator, ranged) => answer,
                () = ctx.env.cancel.cancelled() => return Err(Stop::Canceled),
            };
            // 立即回报；应答可能已经是 `skip` / `go`，回到循环顶部判定。
            post(ctx, Some(std::slice::from_ref(&answer))).await?;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep(ctx.directives.poll_interval().min(remaining)) => {}
            () = ctx.env.cancel.cancelled() => return Err(Stop::Canceled),
        }
        post(ctx, None).await?;
    }
}

/// 发一次 `progress`（可带取样回答），把应答里的指令并入快照。
async fn post(ctx: &Ctx, samples: Option<&[SampleAnswer]>) -> Result<(), Stop> {
    let request = ProgressRequest {
        task_id: &ctx.task_id,
        lease_epoch: ctx.epoch,
        bytes_done: ctx.shared.bytes_done(),
        bytes_total: None,
        files: None,
        parts: None,
        private: None,
        torrent_info: None,
        samples,
    };
    let response: ProgressResponse = ctx
        .env
        .client
        .post_retry("progress", &request, 4)
        .await
        .map_err(|error| api_stop("回报取样结果失败", error))?;
    if response.canceled {
        return Err(Stop::Canceled);
    }
    ctx.directives.absorb(&response);
    Ok(())
}

/// 回答一个挑战：每个区间取一次，逐区间 sha256；任何一步不符（不支持 Range、`If-Range` 不符被回成 200、
/// `Content-Range` 对不上、读不满）整个挑战回答 `ok = false`，服务端按未命中处理。
async fn answer_challenge(
    ctx: &Ctx,
    challenge: &SampleChallenge,
    size: u64,
    validator: Option<&HeaderValue>,
    ranged: bool,
) -> SampleAnswer {
    let mut answer = SampleAnswer {
        idx: ctx.idx,
        nonce: challenge.nonce.clone(),
        ok: false,
        sha256: Vec::new(),
    };
    if !ranged {
        tracing::debug!(task = %ctx.task_id, idx = ctx.idx, "source has no range support; sample answered ok=false");
        return answer;
    }
    let total: u64 = challenge
        .ranges
        .iter()
        .fold(0u64, |sum, [_, len]| sum.saturating_add(*len));
    if challenge.ranges.is_empty()
        || challenge.ranges.len() > MAX_SAMPLE_RANGES
        || total > MAX_SAMPLE_BYTES
    {
        tracing::warn!(task = %ctx.task_id, idx = ctx.idx, ranges = challenge.ranges.len(), total, "sample challenge out of bounds");
        return answer;
    }
    let mut hashes = Vec::with_capacity(challenge.ranges.len());
    for &[offset, len] in &challenge.ranges {
        match sample_range(ctx, offset, len, size, validator).await {
            Ok(hash) => hashes.push(hash),
            Err(reason) => {
                tracing::info!(task = %ctx.task_id, idx = ctx.idx, offset, len, %reason, "sample read failed; answering ok=false");
                return answer;
            }
        }
    }
    answer.ok = true;
    answer.sha256 = hashes;
    answer
}

/// 读来源里 `[offset, offset + len)`，返回小写 hex 的 sha256。
async fn sample_range(
    ctx: &Ctx,
    offset: u64,
    len: u64,
    size: u64,
    validator: Option<&HeaderValue>,
) -> Result<String, String> {
    let last = offset
        .checked_add(len)
        .and_then(|end| end.checked_sub(1))
        .filter(|&last| len > 0 && last < size)
        .ok_or_else(|| format!("区间 {offset}+{len} 越过文件大小 {size}"))?;
    let mut extra = HeaderMap::new();
    let range = HeaderValue::from_str(&format!("bytes={offset}-{last}"))
        .map_err(|error| error.to_string())?;
    extra.insert(RANGE, range);
    if let Some(validator) = validator {
        extra.insert(IF_RANGE, validator.clone());
    }
    let mut response = ctx.send(&extra).await.map_err(|error| error.text)?;
    // 200 = 来源忽略了 Range，或 `If-Range` 不符（内容变了）：都不能当作样本。
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(format!("来源回了 HTTP {}（不是 206）", response.status()));
    }
    let matches = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_content_range)
        .is_some_and(|range| {
            matches!(range, ContentRange::Span { first, last: end, total }
                if first == offset && end == last && total.is_none_or(|total| total == size))
        });
    if !matches {
        return Err("Content-Range 与请求的区间不符".to_owned());
    }
    let mut hasher = Sha256::new();
    let mut read = 0u64;
    loop {
        let chunk = tokio::time::timeout(READ_TIMEOUT, response.chunk())
            .await
            .map_err(|_| "读取样本超时".to_owned())?
            .map_err(|error| error.to_string())?;
        let Some(chunk) = chunk else { break };
        read = read.saturating_add(chunk.len() as u64);
        if read > len {
            return Err("来源给的字节多于请求的区间".to_owned());
        }
        hasher.update(&chunk);
    }
    if read != len {
        return Err(format!("只读到 {read} / {len} 字节"));
    }
    Ok(hex::encode(hasher.finalize()))
}
