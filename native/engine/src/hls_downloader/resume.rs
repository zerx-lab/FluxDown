use std::collections::HashMap;
use std::io::{ErrorKind, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncSeekExt as _;

use super::{
    DownloadError, HlsKeyMethod, HlsSegment, MapKey, SegmentShared, format_resume_checkpoint,
    parse_resume_checkpoint, prefetch_init_segments, resume_is_usable,
};
use crate::db::Db;

const VERSION: &str = "vod1|";
/// 直播录制检查点的标识。流结束后清单只剩最后一个窗口,不能当点播前缀校验。
const LIVE: &str = "live1|";

/// 直播检查点:`已录分片数:字节:下一个期望序号:live1|变体`。
#[cfg(test)]
pub(super) fn format_live_checkpoint(
    recorded: usize,
    bytes: i64,
    next_sequence: u64,
    tag: Option<&str>,
) -> String {
    format!(
        "{recorded}:{bytes}:{next_sequence}:{LIVE}{}",
        tag.unwrap_or_default()
    )
}

/// 检查点属于一次已录到内容的直播录制。
pub(crate) fn has_live_recording(checkpoint: &str) -> bool {
    let (recorded, bytes, _) = parse_resume_checkpoint(checkpoint);
    recorded > 0
        && bytes > 0
        && checkpoint
            .splitn(4, ':')
            .nth(3)
            .is_some_and(|tag| tag.starts_with(LIVE))
}

pub(super) fn has_vod_proof(checkpoint: &str) -> bool {
    checkpoint
        .splitn(4, ':')
        .nth(3)
        .is_some_and(|tag| tag.starts_with(VERSION))
}

fn proof_fields(checkpoint: &str) -> Option<(&str, &str, &str)> {
    let mut fields = checkpoint
        .splitn(4, ':')
        .nth(3)?
        .strip_prefix(VERSION)?
        .splitn(3, '|');
    Some((fields.next()?, fields.next()?, fields.next()?))
}

pub(super) fn checkpoint_tag(checkpoint: &str) -> Option<&str> {
    if has_vod_proof(checkpoint) {
        return proof_fields(checkpoint).map(|(_, _, tag)| tag);
    }
    let tag = checkpoint.splitn(4, ':').nth(3)?;
    Some(tag.strip_prefix(LIVE).unwrap_or(tag))
}

#[derive(Default)]
pub(super) struct SegmentTiming {
    pub(super) start: f64,
    pub(super) discontinuity_sequence: u64,
    // Most recent PROGRAM-DATE-TIME anchor (UTC seconds, nanos, playlist time).
    pub(super) program_date_time: Option<(i64, u32, f64)>,
}

fn hash_bytes(hash: &mut Sha256, value: &[u8]) {
    hash.update((value.len() as u64).to_le_bytes());
    hash.update(value);
}

// Ignore signing parameters, but retain resource selectors such as id, version, and range.
// Unknown query parameters are identity evidence too. They must match to reuse bytes.
pub(super) fn hash_uri(hash: &mut Sha256, uri: &str) {
    let uri = uri.split('#').next().unwrap_or(uri);
    let (resource, query) = uri.split_once('?').unwrap_or((uri, ""));
    hash_bytes(hash, resource.as_bytes());
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let name = pair.split_once('=').map_or(pair, |(name, _)| name);
        if matches!(
            name,
            "sig"
                | "sign"
                | "signature"
                | "token"
                | "exp"
                | "expires"
                | "Signature"
                | "Expires"
                | "Key-Pair-Id"
                | "Policy"
                | "hdnea"
                | "hdnts"
                | "auth_key"
                | "X-Amz-Algorithm"
                | "X-Amz-Credential"
                | "X-Amz-Date"
                | "X-Amz-Expires"
                | "X-Amz-SignedHeaders"
                | "X-Amz-Signature"
                | "X-Amz-Security-Token"
                | "X-Goog-Algorithm"
                | "X-Goog-Credential"
                | "X-Goog-Date"
                | "X-Goog-Expires"
                | "X-Goog-SignedHeaders"
                | "X-Goog-Signature"
        ) {
            continue;
        }
        hash_bytes(hash, pair.as_bytes());
    }
    hash_bytes(hash, b"");
}

fn hash_range(hash: &mut Sha256, range: Option<(u64, u64)>) {
    hash.update([u8::from(range.is_some())]);
    if let Some((offset, length)) = range {
        hash.update(offset.to_le_bytes());
        hash.update(length.to_le_bytes());
    }
}

fn hash_start(hash: &mut Sha256, segment: &HlsSegment) {
    hash.update(segment.sequence.to_le_bytes());
    hash.update(segment.timing.start.to_le_bytes());
    hash.update(segment.timing.discontinuity_sequence.to_le_bytes());
    hash.update([u8::from(segment.discontinuity)]);
    hash.update([u8::from(segment.timing.program_date_time.is_some())]);
    if let Some((seconds, nanos, start)) = segment.timing.program_date_time {
        hash.update(seconds.to_le_bytes());
        hash.update(nanos.to_le_bytes());
        hash.update(start.to_le_bytes());
    }
}

/// Hash state through `end` complete segments. The checkpoint's layout digest
/// also describes the next segment's start, where the resumed bytes will join.
#[derive(Default)]
pub(super) struct VodProof {
    layout: Sha256,
    init: Sha256,
    end: usize,
}

impl VodProof {
    fn hash_layout(&mut self, segments: &[HlsSegment], end: usize) {
        for (idx, segment) in segments.iter().enumerate().take(end).skip(self.end) {
            hash_start(&mut self.layout, segment);
            self.layout.update(segment.duration.to_le_bytes());
            hash_uri(&mut self.layout, &segment.uri);
            hash_range(&mut self.layout, segment.byte_range);
            let key = segment
                .key
                .as_ref()
                .filter(|key| key.method == HlsKeyMethod::Aes128);
            self.layout.update([u8::from(key.is_some())]);
            if let Some(key) = key {
                hash_uri(&mut self.layout, &key.uri);
                hash_bytes(
                    &mut self.layout,
                    key.iv.as_deref().unwrap_or_default().as_bytes(),
                );
            }
            self.layout.update([u8::from(segment.map.is_some())]);
            if let Some(map) = &segment.map {
                hash_uri(&mut self.layout, &map.uri);
                hash_range(&mut self.layout, map.byte_range);
                self.layout.update([u8::from(writes_map(segments, idx))]);
            }
        }
    }

    fn layout_digest(&self, segments: &[HlsSegment], end: usize) -> String {
        let mut layout = self.layout.clone();
        if let Some(next) = segments.get(end) {
            hash_start(&mut layout, next);
        }
        hex::encode(layout.finalize())
    }

    fn hash_init(
        &mut self,
        segments: &[HlsSegment],
        end: usize,
        maps: &HashMap<MapKey, Vec<u8>>,
    ) -> bool {
        for (idx, segment) in segments.iter().enumerate().take(end).skip(self.end) {
            if let Some(map) = &segment.map
                && writes_map(segments, idx)
            {
                let Some(bytes) = maps.get(&(map.uri.clone(), map.byte_range)) else {
                    return false;
                };
                hash_bytes(&mut self.init, bytes);
            }
        }
        true
    }
}

fn writes_map(segments: &[HlsSegment], idx: usize) -> bool {
    idx == 0 || segments[idx - 1].map != segments[idx].map
}

pub(super) fn format_vod_checkpoint(
    proof: &mut Option<VodProof>,
    track: &ResumeTrack<'_>,
    maps: &HashMap<MapKey, Vec<u8>>,
    end: usize,
    bytes: i64,
) -> String {
    if let Some(current) = proof
        && current.hash_init(track.segments, end, maps)
    {
        current.hash_layout(track.segments, end);
        current.end = end;
        let layout = current.layout_digest(track.segments, end);
        let init = hex::encode(current.init.clone().finalize());
        let tag = track.tag.unwrap_or_default();
        return format!(
            "{end}:{bytes}:{}:{VERSION}{layout}|{init}|{tag}",
            track.media_sequence
        );
    }
    *proof = None;
    format_resume_checkpoint(end, bytes, track.media_sequence, track.tag)
}

pub(super) struct ResumeTrack<'a> {
    pub(super) segments: &'a [HlsSegment],
    pub(super) media_sequence: u64,
    pub(super) path: &'a Path,
    pub(super) resume_key: &'a str,
    pub(super) tag: Option<&'a str>,
    pub(super) filter_key: &'a str,
    pub(super) filter: &'a str,
}

pub(super) struct VodResume {
    pub(super) first_idx: usize,
    pub(super) bytes: i64,
    pub(super) proof: Option<VodProof>,
    pub(super) maps: HashMap<MapKey, Vec<u8>>,
    file_size: i64,
    filter_changed: bool,
}

impl VodResume {
    pub(super) async fn validate(
        shared: &SegmentShared,
        track: &ResumeTrack<'_>,
        saved: Option<&str>,
        replacing: bool,
        abandon: bool,
    ) -> Result<Self, DownloadError> {
        let stored = shared.db.get_config(track.filter_key).await?;
        let filter_changed = stored.as_deref().unwrap_or_default() != track.filter;
        let mut resume = Self {
            first_idx: 0,
            bytes: 0,
            proof: Some(VodProof::default()),
            maps: HashMap::new(),
            file_size: 0,
            filter_changed,
        };
        let Some(saved) = saved else {
            return Ok(resume);
        };
        let (idx, bytes, saved_seq) = parse_resume_checkpoint(saved);
        let sequence_changed = match saved_seq {
            Some(seq) => seq != track.media_sequence,
            None => track.segments.iter().any(|segment| {
                segment
                    .key
                    .as_ref()
                    .is_some_and(|key| key.method == HlsKeyMethod::Aes128 && key.iv.is_none())
            }),
        };
        let file_size = match tokio::fs::metadata(track.path).await {
            Ok(metadata) => i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            Err(error) if error.kind() == ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };
        if !resume_is_usable(
            idx,
            bytes,
            file_size,
            track.segments.len(),
            sequence_changed,
            abandon || filter_changed,
        ) {
            return Ok(resume);
        }
        if let Some((layout, init, _)) = proof_fields(saved) {
            let mut proof = VodProof::default();
            proof.hash_layout(track.segments, idx);
            if layout != proof.layout_digest(track.segments, idx) {
                return Ok(resume);
            }
            prefetch_init_segments(shared, &track.segments[..idx], &mut resume.maps).await?;
            if !proof.hash_init(track.segments, idx, &resume.maps)
                || init != hex::encode(proof.init.clone().finalize())
            {
                return Ok(resume);
            }
            proof.end = idx;
            resume.proof = Some(proof);
        } else if replacing || has_vod_proof(saved) {
            return Ok(resume);
        } else {
            // Legacy prefixes can continue on their original source. Don't create proof
            // from a new manifest for bytes that predate persisted evidence.
            resume.proof = None;
        }
        resume.first_idx = idx;
        resume.bytes = bytes;
        resume.file_size = file_size;
        Ok(resume)
    }

    pub(super) async fn open(
        &mut self,
        db: &Db,
        track: &ResumeTrack<'_>,
    ) -> Result<File, DownloadError> {
        let file = if self.first_idx == 0 {
            // Invalidate the old offset before overwriting bytes. A failed DB update
            // must leave both the original checkpoint and its file intact.
            let checkpoint = format_vod_checkpoint(&mut self.proof, track, &self.maps, 0, 0);
            db.set_config(track.resume_key, &checkpoint).await?;
            File::create(track.path).await?
        } else {
            // Windows append-only handles cannot truncate a partial segment or roll back a write.
            let mut file = OpenOptions::new().write(true).open(track.path).await?;
            let offset = self.bytes as u64;
            if self.bytes < self.file_size {
                file.set_len(offset).await?;
            }
            file.seek(SeekFrom::Start(offset)).await?;
            file
        };
        if self.filter_changed {
            if track.filter.is_empty() {
                db.delete_config(track.filter_key).await?;
            } else {
                db.set_config(track.filter_key, track.filter).await?;
            }
        }
        Ok(file)
    }
}
