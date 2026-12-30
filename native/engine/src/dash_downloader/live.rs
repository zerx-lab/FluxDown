//! Dynamic MPD adapter. A snapshot only grants access to available complete
//! segments. The recording store owns the per-track durable end timestamps.
mod manifest;
mod network;
mod timeline;

use super::{
    Control, DownloadError, DownloadParams, DownloadSpec, Rendered, TEMP_EXT, build_audio_path,
    dash_resume_key, journal, output, output_name, record_audio_output, render_tracks,
};
use crate::intercept::ctx::SegmentTrack;
use crate::publication::ReusePublication;
use crate::recording::store::{self, Track};
use manifest::{Plan, TrackPlan};
use network::Meter;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use timeline::{Unit, presentation};
use tokio::time::Instant;

use manifest::Selection;
pub(super) use manifest::parse_manifest;
type Snapshot = (dash_mpd::MPD, String, bytes::Bytes);
const MAX_IDLE: Duration = Duration::from_secs(180);
const MAX_MISSING: u8 = 3;

#[derive(Debug)]
enum FollowError {
    Transfer(DownloadError),
    Finish {
        reason: &'static str,
        error: DownloadError,
    },
}

impl From<DownloadError> for FollowError {
    fn from(error: DownloadError) -> Self {
        Self::Transfer(error)
    }
}

impl FollowError {
    fn idle() -> Self {
        Self::Finish {
            reason: "DASH 长时间没有新媒体，已保存录制内容",
            error: invalid("no new media within recording timeout"),
        }
    }

    // A failed request is not evidence that the live presentation ended.
    // Only a repeated, explicit origin refusal can seal a saved recording.
    fn refresh(error: DownloadError) -> Self {
        use reqwest::StatusCode as Status;
        if matches!(&error, DownloadError::Request(e) if matches!(
            e.status(),
            Some(Status::UNAUTHORIZED | Status::FORBIDDEN | Status::NOT_FOUND | Status::GONE)
        )) {
            Self::manifest(error)
        } else {
            Self::Transfer(error)
        }
    }

    fn manifest(error: DownloadError) -> Self {
        // Pause/delete and local persistence failures are not manifest endings.
        if matches!(error, DownloadError::Cancelled | DownloadError::Db(_)) {
            Self::Transfer(error)
        } else {
            Self::Finish {
                reason: "DASH 清单已不可用或改变，已保存录制内容",
                error,
            }
        }
    }
}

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
    video: Cursor,
    audio: Cursor,
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    start: Option<u64>,
    init: Option<sha2::digest::Output<Sha256>>,
}

impl Cursor {
    fn tag(self, base: &str) -> String {
        match (self.start, self.init) {
            (Some(t), Some(hash)) => format!("{base}|{t}:{hash:x}"),
            (Some(t), None) => format!("{base}|{t}"),
            (None, _) => format!("{base}|-"),
        }
    }
}

fn decode(raw: &str) -> Result<(&str, Cursor), DownloadError> {
    let (base, start) = store::identity(raw)
        .and_then(|s| s.rsplit_once('|'))
        .ok_or_else(|| invalid("unrecognized checkpoint"))?;
    let (start, init) = match start.split_once(':') {
        Some((start, digest)) => {
            let mut hash = sha2::digest::Output::<Sha256>::default();
            hex::decode_to_slice(digest, &mut hash)
                .map_err(|_| invalid("invalid initialization digest"))?;
            (start, Some(hash))
        }
        None => (start, None),
    };
    let start = if start == "-" {
        None
    } else {
        Some(
            start
                .parse()
                .map_err(|_| invalid("invalid segment start"))?,
        )
    };
    Ok((base, Cursor { start, init }))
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
    let (identity, video) = decode(raw)?;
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
        video,
        audio: audio.map(|(_, cursor)| cursor).unwrap_or_default(),
    }))
}

struct Writer {
    track: Track,
    idle_since: Instant,
    cursor: Cursor,
    // Signed locators are only a session cache, never part of the checkpoint.
    verified: Option<super::DashSegment>,
    missing: u8,
}

impl Writer {
    fn new(track: Track, cursor: Cursor) -> Result<Self, DownloadError> {
        let last_start = cursor.start;
        if last_start.is_some() != track.next().is_some()
            || last_start.is_some() && last_start >= track.next()
        {
            return Err(invalid("invalid committed segment"));
        }
        Ok(Self {
            track,
            idle_since: Instant::now(),
            cursor,
            verified: None,
            missing: 0,
        })
    }

    fn check_initialization(&self, initialized: bool) -> Result<(), DownloadError> {
        if self.cursor.init.is_some() != (self.track.units() > 0 && initialized) {
            return Err(invalid("missing or unexpected initialization digest"));
        }
        Ok(())
    }

    fn check(&self, plan: &TrackPlan) -> Result<(), DownloadError> {
        if let (Some(start), Some(end)) = (self.cursor.start, self.track.next()) {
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

    fn deadline(&self, peer: Option<&Writer>) -> Instant {
        peer.map_or(self.idle_since, |other| {
            self.idle_since.min(other.idle_since)
        }) + MAX_IDLE
    }

    async fn verify_init(
        &mut self,
        run: &mut Run<'_>,
        plan: &TrackPlan,
        deadline: Instant,
    ) -> Result<(), FollowError> {
        if let (Some(expected), Some(init)) = (self.cursor.init, &plan.init)
            && !self
                .verified
                .as_ref()
                .is_some_and(|old| old.fetch_url() == init.fetch_url() && old.range == init.range)
        {
            let data = run.segment(init, deadline).await?;
            if Sha256::digest(data) != expected {
                return Err(invalid("initialization content changed").into());
            }
            self.verified = Some(init.clone());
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
        deadline: Instant,
    ) -> Result<(), FollowError> {
        let p = run.p;
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled.into());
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
        let mut cursor = Cursor {
            start: Some(unit.start),
            init: self.cursor.init,
        };
        if let Some(segment) = segment {
            let init = if self.track.units() == 0
                && let Some(init) = &plan.init
            {
                let data = run.segment(init, deadline).await?;
                cursor.init = Some(Sha256::digest(&data));
                self.verified = Some(init.clone());
                data
            } else {
                Vec::new()
            };
            match run.segment(&segment, deadline).await {
                Ok(media) => {
                    self.track.set_next_identity(cursor.tag(&run.identity))?;
                    self.track.append(unit.end, &init, &media).await?;
                    self.idle_since = Instant::now();
                    self.missing = 0;
                    run.meter.commit(p, init.len() + media.len()).await?;
                }
                Err(FollowError::Transfer(DownloadError::Request(error)))
                    if error.status() == Some(reqwest::StatusCode::NOT_FOUND) =>
                {
                    // A complete response is never appended on a 404. If init
                    // was just fetched, its bytes/digest are still uncommitted.
                    cursor.init = self.cursor.init;
                    self.track.set_next_identity(cursor.tag(&run.identity))?;
                    self.track.skip(unit.end).await?;
                    self.cursor = cursor;
                    self.missing = self.missing.saturating_add(1);
                    crate::media_output::record_warning(
                        p,
                        format!(
                            "DASH {}录制缺口：{}–{} (timescale {}, HTTP 404)",
                            role.label(),
                            unit.start,
                            unit.end,
                            plan.scale
                        ),
                    )
                    .await;
                    if self.missing >= MAX_MISSING {
                        return Err(FollowError::Finish {
                            reason: "DASH 连续分片不存在，已保存录制内容",
                            error: error.into(),
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        } else {
            self.track.set_next_identity(cursor.tag(&run.identity))?;
            self.track.skip(unit.end).await?;
        }
        self.cursor = cursor;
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
    // Bound the whole request (including retries, throttling and trickle bodies),
    // but never drop a store append once it has obtained its write permit.
    async fn segment(
        &mut self,
        segment: &super::DashSegment,
        deadline: Instant,
    ) -> Result<Vec<u8>, FollowError> {
        tokio::select! {
            biased;
            _ = self.p.cancel_token.cancelled() => Err(DownloadError::Cancelled.into()),
            _ = tokio::time::sleep_until(deadline) => Err(FollowError::idle()),
            data = self.meter.segment(self.p, self.spec, segment) => {
                if Instant::now() >= deadline {
                    return Err(FollowError::idle());
                }
                data.map_err(Into::into)
            }
        }
    }

    async fn consume(
        &mut self,
        snapshot: &Snapshot,
        plan: &Plan,
        video: &mut Writer,
        audio: &mut Option<Writer>,
    ) -> Result<(), FollowError> {
        video.check(&plan.video).map_err(FollowError::manifest)?;
        let mut pictures = plan
            .video
            .pending(self.p, snapshot, SegmentTrack::Video, video.track.next())
            .await?
            .into_iter()
            .peekable();
        let sound = match (audio.as_mut(), plan.audio.as_ref()) {
            (Some(writer), Some(track)) => {
                writer.check(track).map_err(FollowError::manifest)?;
                track
                    .pending(self.p, snapshot, SegmentTrack::Audio, writer.track.next())
                    .await?
            }
            (None, None) => Vec::new(),
            _ => return Err(FollowError::manifest(invalid("audio track changed"))),
        };
        // A final static window can be completely local. Expired init URLs
        // cannot affect decoding unless we append more media.
        if pictures.peek().is_none() && sound.is_empty() {
            return Ok(());
        }
        // Validate both committed tracks before either can advance.
        let deadline = video.deadline(audio.as_ref());
        video.verify_init(self, &plan.video, deadline).await?;
        if let (Some(writer), Some(track)) = (audio.as_mut(), plan.audio.as_ref()) {
            writer.verify_init(self, track, deadline).await?;
        }
        // Interleave by presentation start, not segment count: different audio
        // and video clocks and segment lengths must not delay one entire track.
        if let (Some(writer), Some(track)) = (audio.as_mut(), plan.audio.as_ref()) {
            for (unit, segment) in sound {
                let start = presentation(unit.start, track.offset, track.scale);
                while let Some((v, seg)) = pictures.next_if(|(v, _)| {
                    presentation(v.start, plan.video.offset, plan.video.scale) <= start
                }) {
                    let deadline = video.deadline(Some(writer));
                    video
                        .write(self, &plan.video, SegmentTrack::Video, v, seg, deadline)
                        .await?;
                }
                let deadline = writer.deadline(Some(video));
                writer
                    .write(self, track, SegmentTrack::Audio, unit, segment, deadline)
                    .await?;
            }
        }
        for (unit, segment) in pictures {
            let deadline = video.deadline(audio.as_ref());
            video
                .write(
                    self,
                    &plan.video,
                    SegmentTrack::Video,
                    unit,
                    segment,
                    deadline,
                )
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
    ) -> Result<(), FollowError> {
        loop {
            self.consume(&snapshot, &plan, video, audio).await?;
            let Some(interval) = plan.interval else {
                return Ok(());
            };
            // Future entries are normal, not failed requests. Only a durable
            // media append renews a track's deadline, never an MPD refresh.
            let deadline = video.deadline(audio.as_ref());
            tokio::select! {
                biased;
                _ = self.p.cancel_token.cancelled() => return Err(DownloadError::Cancelled.into()),
                _ = tokio::time::sleep_until(deadline) => return Err(FollowError::idle()),
                _ = tokio::time::sleep(interval) => {}
            }
            // An overdue network request is not an observed empty window.
            snapshot = tokio::select! {
                biased;
                _ = self.p.cancel_token.cancelled() => return Err(DownloadError::Cancelled.into()),
                _ = tokio::time::sleep_until(deadline) => return Err(invalid("manifest refresh timed out").into()),
                next = self.meter.refresh(self.p, self.spec, &snapshot.1) => next.map_err(FollowError::refresh)?,
            };
            plan = selection
                .plan(
                    &snapshot,
                    video.cursor.start,
                    audio.as_ref().and_then(|a| a.cursor.start),
                )
                .map_err(FollowError::manifest)?;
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
    let plan = selection.plan(&snapshot, None, None)?;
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
        &Cursor::default().tag(&identity),
    )
    .await?;
    let mut video = Writer::new(track, Cursor::default())?;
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
        matches!(result, Err(FollowError::Finish { error: DownloadError::Other(message), .. }) if message.contains("no new media"))
    );
    Ok(())
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn trickling_media_cannot_outlive_absolute_deadline() -> Result<(), DownloadError> {
    use crate::dash_downloader::tests::live::{Fixture, mpd};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let fixture = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let p = fixture.params(&format!("http://{}/m.mpd", listener.local_addr()?), false);
    let raw =
        mpd(true, 0, 0, false, "slow").replace(r#"initialization="$RepresentationID$-init""#, "");
    let snapshot = (parse_manifest(raw.as_bytes())?, p.url.clone(), raw.into());
    let selection = Selection::choose(&p, &snapshot).await?;
    let plan = selection.plan(&snapshot, None, None)?;
    let control = Control::new(&p.task_id);
    let path = partial(&Path::new(&p.save_dir).join(&p.file_name));
    let track = Track::open(
        &p.db,
        &control,
        &path,
        &dash_resume_key(&p.task_id),
        false,
        &Cursor::default().tag("dash:slow"),
    )
    .await?;
    let mut video = Writer::new(track, Cursor::default())?;
    let spec = DownloadSpec::new(p.spec.clone());
    let mut run = Run {
        p: &p,
        spec: &spec,
        meter: Meter::new(0),
        identity: "dash:slow".to_owned(),
    };
    let mut sent = 0;
    let server = async {
        let (mut socket, _) = listener.accept().await?;
        let mut request = [0; 4096];
        assert!(socket.read(&mut request).await? > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
            .await?;
        for _ in 0..100 {
            socket.write_all(b"x").await?;
            sent += 1;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        Ok::<_, std::io::Error>(())
    };
    video.idle_since = Instant::now() - MAX_IDLE + Duration::from_millis(500);
    let mut audio = None;
    let result = tokio::select! {
        result = run.consume(&snapshot, &plan, &mut video, &mut audio) => result,
        finished = server => {
            finished?;
            return Err(invalid("trickle outlived media deadline"));
        }
        _ = tokio::time::sleep(Duration::from_secs(3)) => return Err(invalid("request hung")),
    };
    assert!(sent > 1);
    assert!(
        matches!(result, Err(FollowError::Finish { error: DownloadError::Other(message), .. }) if message.contains("no new media"))
    );
    assert_eq!(video.track.units(), 0);
    assert_eq!(tokio::fs::metadata(path).await?.len(), 0);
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
    snapshot: Option<Snapshot>,
) -> Result<(i64, Arc<Path>, journal::Delivery), DownloadError> {
    if p.spec.method != reqwest::Method::GET {
        return Err(invalid("only HTTP GET is supported"));
    }
    // Fresh starts still validate their manifest before creating any partial.
    // Resumes instead reopen and verify the saved tracks before asking the
    // server for a new snapshot: it may have ended or disappeared.
    let (saved, initial) = match saved {
        Some(saved) => (saved, None),
        None => {
            let snapshot = snapshot.ok_or_else(|| invalid("missing initial manifest"))?;
            let selection = Selection::choose(p, &snapshot).await?;
            let plan = selection.plan(&snapshot, None, None)?;
            (
                Saved {
                    selection,
                    video: Cursor::default(),
                    audio: Cursor::default(),
                },
                Some((snapshot, plan)),
            )
        }
    };
    let Saved {
        selection,
        video: video_cursor,
        audio: audio_cursor,
    } = saved;
    let identity = format!(
        "dash:{}",
        serde_json::to_string(&selection).map_err(std::io::Error::other)?
    );
    let name = output_name(p);
    let target = Path::new(&p.save_dir).join(&name);
    let video_temp = partial(&target);
    let audio_temp = selection
        .has_audio()
        .then(|| partial(&build_audio_path(&target)));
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
            &video_cursor.tag(&identity),
        )
        .await?,
        video_cursor,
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
                &audio_cursor.tag(&identity),
            )
            .await?,
            audio_cursor,
        )?)
    } else {
        if audio_checkpoint {
            return Err(invalid("unexpected audio checkpoint"));
        }
        None
    };
    video.check_initialization(selection.video_initialized())?;
    if let (Some(writer), Some(initialized)) = (audio.as_ref(), selection.audio_initialized()) {
        writer.check_initialization(initialized)?;
    }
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
    let result = async {
        let (snapshot, plan) = match initial {
            Some(initial) => initial,
            None => {
                let deadline = video.deadline(audio.as_ref());
                let snapshot = tokio::select! {
                    biased;
                    _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled.into()),
                    _ = tokio::time::sleep_until(deadline) => return Err(invalid("manifest recovery timed out").into()),
                    result = run.meter.refresh(p, spec, &p.url) => result.map_err(FollowError::refresh)?,
                };
                let plan = selection
                    .plan(
                        &snapshot,
                        video.cursor.start,
                        audio.as_ref().and_then(|a| a.cursor.start),
                    )
                    .map_err(FollowError::manifest)?;
                (snapshot, plan)
            }
        };
        run.follow(&selection, snapshot, plan, &mut video, &mut audio)
            .await
    }
    .await;
    match result {
        Ok(()) => {}
        Err(FollowError::Transfer(DownloadError::Cancelled)) if control.is_saving() => {}
        Err(FollowError::Transfer(error)) => return Err(error),
        Err(FollowError::Finish { reason, error }) => {
            if video.track.units() == 0 {
                return Err(error);
            }
            crate::media_output::record_warning(p, reason.to_owned()).await;
        }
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
    // The manager owns terminal and pause status; do not reactivate a stopped row.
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
        delivery.remove_empty_audio(&p.db, path).await?;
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
    let rendered = render_tracks(p, video, audio, total, target, true).await?;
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
            let chosen = crate::output::claim_output_name_locked(
                &publication,
                &src,
                dir,
                crate::path_guard::file_name(&desired)?,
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
            crate::path_guard::file_name(&desired)?,
            &avoid,
        )
        .await?;
        record_audio_output(p, &actual).await?;
    }
    Ok((size, path))
}
