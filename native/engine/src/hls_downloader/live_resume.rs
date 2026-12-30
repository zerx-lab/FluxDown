//! Distinguish a sealed VOD prefix from a rolling absolute cursor before either
//! adapter opens a file. A legacy third field alone is not a mode discriminator.
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{Control, DownloadError, HlsVariant, Track, VariantId, resume};
use crate::db::Db;
use crate::recording::store;

pub(super) fn conflict() -> DownloadError {
    DownloadError::Other("HLS 录制断点或轨道身份不匹配，已保留原文件".into())
}

#[derive(Clone, Copy)]
pub(super) enum Checkpoint<'a> {
    Fresh,
    Vod,
    Live(&'a str),
    Legacy {
        position: (u64, i64, u64),
        tag: Option<&'a str>,
        explicit_live: bool,
    },
}

// None rejects an ambiguous transition before either track can open a file.
fn recording_mode(saved: Checkpoint<'_>, rolling: bool) -> Option<bool> {
    match saved {
        Checkpoint::Live(_)
        | Checkpoint::Legacy {
            explicit_live: true,
            ..
        } => Some(true),
        Checkpoint::Vod if rolling => None,
        // v0.6.14 stored `0:0:<sequence>:<variant>` before its first segment. With
        // no recorded media there is nothing to protect: download from scratch.
        Checkpoint::Legacy {
            position: (units, bytes, _),
            ..
        } if !rolling && (units == 0 || bytes == 0) => Some(false),
        // ENDLIST cannot tell an old live next_seq from a VOD start_seq.
        Checkpoint::Legacy { .. } if !rolling => None,
        _ => Some(rolling),
    }
}

// (Already covered parents, missed parents, entire snapshot behind cursor).
// Compare the distance, not first + count, so a high sequence cannot wrap.
pub(super) fn live_window(next: Option<u64>, first: u64, count: u64) -> (u64, u64, bool) {
    let Some(next) = next else {
        return (0, 0, false);
    };
    let covered = next.saturating_sub(first);
    (
        covered.min(count),
        first.saturating_sub(next),
        covered > count,
    )
}

pub(super) fn request_segment(gap: bool, dropped: bool) -> bool {
    !gap && !dropped
}

pub(super) enum TailAction {
    Unchanged,
    AttemptOnly,
    CommitSkip,
}

// A failed request suppresses attempts within this run only. Trailing GAPs
// cannot certify that failure as a durable skip on the next open.
pub(super) fn tail_action(saved: Option<u64>, attempted: Option<u64>, last: u64) -> TailAction {
    match attempted {
        Some(next) if next <= last => TailAction::AttemptOnly,
        Some(_) => TailAction::Unchanged,
        None => match saved {
            Some(next) if next > last => TailAction::Unchanged,
            _ => TailAction::CommitSkip,
        },
    }
}

impl<'a> Checkpoint<'a> {
    pub(super) fn parse(raw: Option<&'a str>) -> Result<Self, DownloadError> {
        let Some(raw) = raw else {
            return Ok(Self::Fresh);
        };
        if let Some(id) = store::identity(raw) {
            return id
                .starts_with("hls:")
                .then_some(Self::Live(id))
                .ok_or_else(conflict);
        }
        if resume::has_vod_proof(raw) {
            return Ok(Self::Vod);
        }
        let mut parts = raw.splitn(4, ':');
        let units = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(conflict)?;
        let Some(bytes) = parts.next() else {
            return Ok(Self::Vod);
        };
        let bytes = bytes.parse::<i64>().map_err(|_| conflict())?;
        let Some(seq) = parts.next() else {
            return Ok(Self::Vod);
        };
        let next = seq.parse::<u64>().map_err(|_| conflict())?;
        let raw_tag = parts.next();
        let explicit_live = raw_tag.is_some_and(|tag| tag.starts_with("live1|"));
        if explicit_live && bytes < 0 {
            return Err(conflict());
        }
        let tag = raw_tag
            .map(|tag| tag.strip_prefix("live1|").unwrap_or(tag))
            .filter(|tag| !tag.is_empty());
        if tag.is_some_and(|value| VariantId::decode(value).is_none()) {
            return Err(conflict());
        }
        // The old live writer committed one or more bytes per parent and
        // always advanced next by at least one for every recorded parent.
        if next < units {
            return if explicit_live {
                Err(conflict())
            } else {
                Ok(Self::Vod)
            };
        }
        Ok(Self::Legacy {
            position: (units, bytes, next),
            tag,
            explicit_live,
        })
    }

    pub(super) fn is_recording(self, rolling: bool) -> Result<bool, DownloadError> {
        recording_mode(self, rolling).ok_or_else(conflict)
    }

    pub(super) fn selected(
        self,
        root: &str,
        variants: &[HlsVariant],
        mux: bool,
    ) -> Result<Option<usize>, DownloadError> {
        let Self::Live(expected) = self else {
            return Ok(None);
        };
        let mut matches = variants.iter().enumerate().filter(|(_, variant)| {
            let audio = variant.audio_uri.as_deref().filter(|_| mux);
            identity(
                root,
                &variant.uri,
                Some(&VariantId::of(variant).encode()),
                audio,
            ) == expected
        });
        let (index, _) = matches.next().ok_or_else(conflict)?;
        if matches.next().is_some() {
            return Err(conflict());
        }
        Ok(Some(index))
    }

    pub(super) async fn open(
        self,
        db: &Db,
        control: &Control,
        path: &Path,
        key: &str,
        id: &str,
        tag: Option<&str>,
    ) -> Result<Track, DownloadError> {
        match self {
            Self::Legacy {
                position,
                tag: saved,
                ..
            } if saved == tag => Track::adopt_legacy(db, control, path, key, id, position).await,
            Self::Live(expected) if expected == id => {
                Track::open(db, control, path, key, true, id).await
            }
            Self::Fresh => Track::open(db, control, path, key, false, id).await,
            _ => Err(conflict()),
        }
    }
}

// The public checkpoint tag never stores a URL or credentials. Preserve source
// selectors while ignoring rotating signatures exactly as for VOD proofs.
pub(super) fn identity(
    root: &str,
    playlist: &str,
    variant: Option<&str>,
    audio: Option<&str>,
) -> String {
    let mut hash = Sha256::new();
    resume::hash_uri(&mut hash, root);
    resume::hash_uri(&mut hash, playlist);
    if let Some(audio) = audio {
        resume::hash_uri(&mut hash, audio);
    }
    hash.update(variant.unwrap_or_default().as_bytes());
    format!("hls:{}", hex::encode(hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::{Checkpoint, HlsVariant, VariantId, identity};

    #[test]
    fn explicit_legacy_live_marker_is_not_a_vod_or_ambiguous_cursor() {
        let legacy = Checkpoint::parse(Some("2:8:5:live1|")).unwrap();
        assert!(legacy.is_recording(false).unwrap());
        assert!(legacy.is_recording(true).unwrap());
        assert!(Checkpoint::parse(Some("2:8:1:live1|")).is_err());
        assert!(Checkpoint::parse(Some("2:-8:5:live1|")).is_err());
        for empty in ["0:0:5", "0:0:5:"] {
            let empty = Checkpoint::parse(Some(empty)).unwrap();
            assert!(!empty.is_recording(false).unwrap());
            assert!(empty.is_recording(true).unwrap());
        }
        assert!(
            Checkpoint::parse(Some("2:8:5"))
                .unwrap()
                .is_recording(false)
                .is_err()
        );
    }

    #[test]
    fn rotating_signatures_preserve_the_selected_rendition_but_not_changed_audio() {
        let variant = |name: &str, signature: &str| HlsVariant {
            bandwidth: 500,
            average_bandwidth: None,
            resolution: Some((640, 360)),
            uri: format!("https://cdn.example/video.m3u8?id={name}&sig={signature}"),
            audio_uri: Some(format!(
                "https://cdn.example/audio.m3u8?lang=en&sig={signature}"
            )),
        };
        let root = "https://example.org/master.m3u8";
        let old = variant("main", "old");
        let id = identity(
            root,
            &old.uri,
            Some(&VariantId::of(&old).encode()),
            old.audio_uri.as_deref(),
        );
        let saved = Checkpoint::Live(&id);
        let mut current = [variant("other", "new"), variant("main", "new")];
        assert_eq!(saved.selected(root, &current, true).unwrap(), Some(1));
        current[1].audio_uri = Some("https://cdn.example/audio.m3u8?lang=fr".into());
        assert!(saved.selected(root, &current, true).is_err());
    }
}
