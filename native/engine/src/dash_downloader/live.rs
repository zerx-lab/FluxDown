//! Dynamic MPD adapter. A snapshot only grants access to available complete
//! segments. The recording store owns the per-track durable end timestamps.
mod manifest;
mod network;
mod timeline;

use super::{
    Control, DownloadError, DownloadParams, DownloadSpec, Rendered, TEMP_EXT, build_audio_path,
    dash_resume_key, journal, output, output_name, record_audio_output, render_tracks,
};
use crate::download_manager::content_reuse::ReusePublication;
use crate::intercept::ctx::SegmentTrack;
use crate::recording::store::{self, Track};
use manifest::{Plan, TrackPlan};
use network::Meter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use timeline::{Unit, presentation};
use tokio::time::Instant;

use manifest::Selection;
pub(super) use manifest::parse_manifest;
type Snapshot = (dash_mpd::MPD, String, bytes::Bytes);
const MAX_IDLE: Duration = Duration::from_secs(180);

fn invalid(reason: &str) -> DownloadError {
    DownloadError::Other(format!("DASH recording: {reason}"))
}

pub(super) fn dynamic(mpd: &dash_mpd::MPD) -> bool {
    mpd.mpdtype
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("dynamic"))
}

fn audio_key(id: &str) -> String {
    format!("hls_audio_resume_{id}")
}

pub(super) struct Saved {
    selection: Selection,
    video_start: Option<u64>,
    audio_start: Option<u64>,
}

fn tag(base: &str, start: Option<u64>) -> String {
    match start {
        Some(t) => format!("{base}|{t}"),
        None => format!("{base}|-"),
    }
}

fn decode(raw: &str) -> Result<(&str, Option<u64>), DownloadError> {
    let (base, start) = store::identity(raw)
        .and_then(|s| s.rsplit_once('|'))
        .ok_or_else(|| invalid("unrecognized checkpoint"))?;
    let start = if start == "-" {
        None
    } else {
        Some(
            start
                .parse()
                .map_err(|_| invalid("invalid segment start"))?,
        )
    };
    Ok((base, start))
}

pub(super) async fn resume_selection(p: &DownloadParams) -> Result<Option<Saved>, DownloadError> {
    let primary = p.db.get_config(&dash_resume_key(&p.task_id)).await?;
    let audio = p.db.get_config(&audio_key(&p.task_id)).await?;
    let Some(raw) = primary.as_deref() else {
        if audio.is_some() {
            return Err(invalid("missing primary checkpoint"));
        }
        return Ok(None);
    };
    // The existing static downloader owns both its MPD and direct-pair formats.
    if audio.is_none()
        && (raw.starts_with("dash1;")
            || raw == "dash1"
            || raw.starts_with("dash-pair-video:")
            || raw == crate::db::Db::DASH_FINALIZED_CHECKPOINT)
    {
        return Ok(None);
    }
    if store::committed_version(&p.task_id, &dash_resume_key(&p.task_id), raw).is_none()
        || audio.as_deref().is_some_and(|raw| {
            store::committed_version(&p.task_id, &audio_key(&p.task_id), raw).is_none()
        })
    {
        return Err(invalid("invalid checkpoint binding"));
    }
    let (identity, video_start) = decode(raw)?;
    let json = identity
        .strip_prefix("dash:")
        .ok_or_else(|| invalid("foreign checkpoint"))?;
    let audio = audio.as_deref().map(decode).transpose()?;
    if !p.is_resume || audio.is_some_and(|(base, _)| base != identity) {
        return Err(invalid("inconsistent track checkpoints"));
    }
    let selection = serde_json::from_str(json).map_err(|_| invalid("unknown checkpoint format"))?;
    Ok(Some(Saved {
        selection,
        video_start,
        audio_start: audio.and_then(|(_, t)| t),
    }))
}

struct Writer {
    track: Track,
    idle_since: Instant,
    last_start: Option<u64>,
}

impl Writer {
    fn new(track: Track, last_start: Option<u64>) -> Result<Self, DownloadError> {
        if last_start.is_some() != track.next().is_some()
            || last_start.is_some() && last_start >= track.next()
        {
            return Err(invalid("invalid committed segment"));
        }
        Ok(Self {
            track,
            idle_since: Instant::now(),
            last_start,
        })
    }

    fn check(&self, plan: &TrackPlan) -> Result<(), DownloadError> {
        if let (Some(start), Some(end)) = (self.last_start, self.track.next()) {
            let units = &plan.window;
            let index = units.partition_point(|u| u.end <= start);
            if units
                .get(index)
                .is_some_and(|u| u.start < end && (u.start != start || u.end != end))
            {
                return Err(invalid("committed segment duration changed"));
            }
        }
        Ok(())
    }

    async fn write(
        &mut self,
        run: &mut Run<'_>,
        plan: &TrackPlan,
        role: SegmentTrack,
        unit: Unit,
        segment: Option<super::DashSegment>,
    ) -> Result<(), DownloadError> {
        let p = run.p;
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        if let Some(next) = self.track.next()
            && unit.start > next
        {
            crate::media_output::record_warning(
                p,
                format!(
                    "DASH {}录制缺口：{next}–{} (timescale {})",
                    role.label(),
                    unit.start,
                    plan.scale
                ),
            )
            .await;
        }
        if let Some(segment) = segment {
            let init = if self.track.units() == 0
                && let Some(init) = &plan.init
            {
                run.meter.segment(p, run.spec, init).await?
            } else {
                Vec::new()
            };
            let media = run.meter.segment(p, run.spec, &segment).await?;
            self.track
                .set_next_identity(tag(&run.identity, Some(unit.start)))?;
            self.track.append(unit.end, &init, &media).await?;
            self.idle_since = Instant::now();
            run.meter.commit(p, init.len() + media.len()).await?;
        } else {
            self.track
                .set_next_identity(tag(&run.identity, Some(unit.start)))?;
            self.track.skip(unit.end).await?;
        }
        self.last_start = Some(unit.start);
        Ok(())
    }
}

struct Run<'a> {
    p: &'a DownloadParams,
    spec: &'a DownloadSpec,
    meter: Meter,
    identity: String,
}

impl Run<'_> {
    async fn consume(
        &mut self,
        snapshot: &Snapshot,
        plan: &Plan,
        video: &mut Writer,
        audio: &mut Option<Writer>,
    ) -> Result<(), DownloadError> {
        video.check(&plan.video)?;
        let mut pictures = plan
            .video
            .pending(self.p, snapshot, SegmentTrack::Video, video.track.next())
            .await?
            .into_iter()
            .peekable();
        let sound = match (audio.as_mut(), plan.audio.as_ref()) {
            (Some(writer), Some(track)) => {
                writer.check(track)?;
                track
                    .pending(self.p, snapshot, SegmentTrack::Audio, writer.track.next())
                    .await?
            }
            (None, None) => Vec::new(),
            _ => return Err(invalid("audio track changed")),
        };
        // Interleave by presentation start, not segment count: different audio
        // and video clocks and segment lengths must not delay one entire track.
        if let (Some(writer), Some(track)) = (audio.as_mut(), plan.audio.as_ref()) {
            for (unit, segment) in sound {
                let start = presentation(unit.start, track.offset, track.scale);
                while let Some((v, seg)) = pictures.next_if(|(v, _)| {
                    presentation(v.start, plan.video.offset, plan.video.scale) <= start
                }) {
                    video
                        .write(self, &plan.video, SegmentTrack::Video, v, seg)
                        .await?;
                }
                writer
                    .write(self, track, SegmentTrack::Audio, unit, segment)
                    .await?;
            }
        }
        for (unit, segment) in pictures {
            video
                .write(self, &plan.video, SegmentTrack::Video, unit, segment)
                .await?;
        }
        Ok(())
    }

    async fn follow(
        &mut self,
        selection: &Selection,
        mut snapshot: Snapshot,
        mut plan: Plan,
        video: &mut Writer,
        audio: &mut Option<Writer>,
    ) -> Result<(), DownloadError> {
        loop {
            self.consume(&snapshot, &plan, video, audio).await?;
            let Some(interval) = plan.interval else {
                return Ok(());
            };
            // Future entries are normal, not failed requests. Only a durable
            // media append renews a track's deadline, never an MPD refresh.
            let since = audio
                .as_ref()
                .map_or(video.idle_since, |a| a.idle_since.min(video.idle_since));
            snapshot = tokio::select! {
                biased;
                _ = self.p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                _ = tokio::time::sleep_until(since + MAX_IDLE) => return Err(invalid("no new media within recording timeout")),
                next = async {
                    tokio::time::sleep(interval).await;
                    self.meter.refresh(self.p, self.spec, &snapshot.1).await
                } => next?,
            };
            plan = selection.plan(&snapshot)?;
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn future_only_snapshot_does_not_renew_expired_media_deadline() -> Result<(), DownloadError> {
    use crate::dash_downloader::tests::live::{Fixture, mpd};

    let fixture = Fixture::new().await;
    let p = fixture.params("http://127.0.0.1/m.mpd", false);
    let raw = mpd(true, 100_000_000_000, 0, false, "future");
    let snapshot = (parse_manifest(raw.as_bytes())?, p.url.clone(), raw.into());
    let selection = Selection::choose(&p, &snapshot).await?;
    let plan = selection.plan(&snapshot)?;
    assert!(plan.video.window.is_empty());
    let identity = format!(
        "dash:{}",
        serde_json::to_string(&selection).map_err(std::io::Error::other)?
    );
    let control = Control::new(&p.task_id);
    let track = Track::open(
        &p.db,
        &control,
        &partial(&Path::new(&p.save_dir).join(&p.file_name)),
        &dash_resume_key(&p.task_id),
        false,
        &tag(&identity, None),
    )
    .await?;
    let mut video = Writer::new(track, None)?;
    video.idle_since = Instant::now() - MAX_IDLE;
    let spec = DownloadSpec::new(p.spec.clone());
    let mut run = Run {
        p: &p,
        spec: &spec,
        meter: Meter::new(0),
        identity,
    };
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        run.follow(&selection, snapshot, plan, &mut video, &mut None),
    )
    .await
    .map_err(|_| invalid("expired deadline was renewed"))?;
    assert!(
        matches!(result, Err(DownloadError::Other(message)) if message.contains("no new media"))
    );
    Ok(())
}

fn partial(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(TEMP_EXT);
    name.into()
}

pub(super) async fn record(
    p: &mut DownloadParams,
    spec: &DownloadSpec,
    control: &Control,
    saved: Option<Saved>,
    snapshot: Snapshot,
) -> Result<(i64, Arc<Path>, journal::Delivery), DownloadError> {
    if p.spec.method != reqwest::Method::GET {
        return Err(invalid("only HTTP GET is supported"));
    }
    let Saved {
        selection,
        video_start,
        audio_start,
    } = match saved {
        Some(saved) => saved,
        None => Saved {
            selection: Selection::choose(p, &snapshot).await?,
            video_start: None,
            audio_start: None,
        },
    };
    let plan = selection.plan(&snapshot)?;
    let identity = format!(
        "dash:{}",
        serde_json::to_string(&selection).map_err(std::io::Error::other)?
    );
    let name = output_name(p);
    let target = Path::new(&p.save_dir).join(&name);
    let video_temp = partial(&target);
    let audio_temp = plan
        .audio
        .as_ref()
        .map(|_| partial(&build_audio_path(&target)));
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let mut video = Writer::new(
        Track::open(
            &p.db,
            control,
            &video_temp,
            &dash_resume_key(&p.task_id),
            p.is_resume,
            &tag(&identity, video_start),
        )
        .await?,
        video_start,
    )?;
    let key = audio_key(&p.task_id);
    let audio_checkpoint = p.db.get_config(&key).await?.is_some();
    let mut audio = if let Some(path) = &audio_temp {
        if !audio_checkpoint && video.track.next().is_some() {
            return Err(invalid("missing audio checkpoint"));
        }
        let _lease = output::reserve_audio_partial(&p.db, &p.task_id, path, false).await?;
        Some(Writer::new(
            Track::open(
                &p.db,
                control,
                path,
                &key,
                p.is_resume,
                &tag(&identity, audio_start),
            )
            .await?,
            audio_start,
        )?)
    } else {
        if audio_checkpoint {
            return Err(invalid("unexpected audio checkpoint"));
        }
        None
    };
    let bytes = |video: &Writer, audio: &Option<Writer>| {
        video
            .track
            .bytes()
            .checked_add(audio.as_ref().map_or(0, |a| a.track.bytes()))
            .ok_or_else(|| invalid("size overflow"))
    };
    let baseline = bytes(&video, &audio)?;
    p.db.update_task_file_info(&p.task_id, &name, 0).await?;
    p.db.update_task_progress(&p.task_id, baseline).await?;
    if p.cancel_token.is_cancelled() || !p.db.start_prepared(&p.task_id).await? {
        return Err(DownloadError::Cancelled);
    }
    let mut run = Run {
        p,
        spec,
        meter: Meter::new(baseline),
        identity,
    };
    run.meter.progress(p, false, Some(&name), false).await?;
    match run
        .follow(&selection, snapshot, plan, &mut video, &mut audio)
        .await
    {
        Ok(()) => {}
        Err(DownloadError::Cancelled) if control.is_saving() => {}
        Err(error) => return Err(error),
    }
    let total = bytes(&video, &audio)?;
    let has_video = video.track.units() > 0;
    let has_audio = audio.as_ref().is_some_and(|a| a.track.units() > 0);
    drop((video, audio));
    if p.cancel_token.is_cancelled() && !control.is_saving() {
        return Err(DownloadError::Cancelled);
    }
    let seal = control.seal(has_video)?;
    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());
    p.db.update_task_status(&p.task_id, 5, "").await?;
    run.meter.progress(p, false, Some(&name), true).await?;
    let recorded_audio = audio_temp.as_deref().filter(|_| has_audio);
    let delivery = journal::begin(
        &p.db,
        &p.task_id,
        seal,
        &video_temp,
        recorded_audio,
        &target,
    )
    .await?;
    p.cancel_token = tokio_util::sync::CancellationToken::new();
    p.overwrite = crate::file_exists::OverwritePolicy::Never;
    if !has_audio && let Some(path) = audio_temp.as_deref() {
        output::remove_muxed_audio(&p.db, &p.task_id, path, true).await?;
    }
    let (size, path) = publish(p, &target, &video_temp, recorded_audio, total).await?;
    p.db.update_task_progress(&p.task_id, size).await?;
    Ok((size, path, delivery))
}

async fn publish(
    p: &DownloadParams,
    target: &Path,
    video: &Path,
    audio: Option<&Path>,
    total: i64,
) -> Result<(i64, Arc<Path>), DownloadError> {
    use crate::media_output::{self, Produced};
    let dir = target.parent().ok_or_else(|| invalid("invalid target"))?;
    let avoid = media_output::sibling_avoid(p).await;
    let rendered = render_tracks(p, video, audio, total, target).await?;
    let separate = matches!(rendered, Rendered::Separate);
    let (path, size) = match rendered {
        Rendered::Product(product) => {
            media_output::adopt_product(p, dir, product, None, &avoid).await?
        }
        other => {
            let (src, desired) = match other {
                Rendered::Output(Produced::File { path, ext }) => {
                    (path, target.with_extension(ext))
                }
                Rendered::Output(Produced::Keep { ext: Some(ext) }) => {
                    (video.to_owned(), target.with_extension(ext))
                }
                _ => (video.to_owned(), target.to_owned()),
            };
            let publication = ReusePublication::lock(&p.db).await;
            let chosen = crate::downloader::claim_output_name_locked(
                &publication,
                &src,
                dir,
                output::file_name(&desired)?,
                &p.overwrite,
                &avoid,
                separate,
            )
            .await?;
            let path = dir.join(&chosen);
            let size = if separate {
                total
            } else {
                i64::try_from(tokio::fs::metadata(&path).await?.len())
                    .map_err(|_| invalid("size overflow"))?
            };
            p.db.update_task_file_info(&p.task_id, &chosen, size)
                .await?;
            (publication.protect_intermediate(path), size)
        }
    };
    if separate && let Some(audio) = audio {
        let desired = build_audio_path(&path);
        let actual = output::publish_numbered_audio(
            &p.db,
            &p.task_id,
            audio,
            dir,
            output::file_name(&desired)?,
            &avoid,
        )
        .await?;
        record_audio_output(p, &actual).await?;
    }
    Ok((size, path))
}
