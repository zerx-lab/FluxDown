use super::timeline::{self, Clock, Unit};
use super::{Snapshot, dynamic, invalid};
use crate::dash_downloader::{
    DashSegment, DownloadError, DownloadParams, filter_segments, is_audio_adaptation,
    is_video_adaptation, join_base, merged_segment_template, parse_byte_range, resolve_base_url,
    resolve_url_template, select_video,
};
use crate::intercept::ctx::SegmentTrack;
use dash_mpd::{AdaptationSet, MPD, Period, Representation, SegmentTemplate};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    period: Option<String>,
    start: Duration,
    epoch: (i64, u32),
    video: Rendition,
    audio: Option<Rendition>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Rendition {
    adaptation: Option<String>,
    id: String,
    codec: Option<String>,
    mime: Option<String>,
    width: Option<u64>,
    height: Option<u64>,
    sampling: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    channels: Vec<(String, Option<String>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel_count: Option<u32>,
    language: Option<String>,
    scale: u64,
    offset: u64,
    initialized: bool,
}

type Pair<'a> = (&'a AdaptationSet, &'a Representation);

fn describe((a, r): Pair<'_>, t: &SegmentTemplate) -> Result<Rendition, DownloadError> {
    let id =
        r.id.as_ref()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("missing Representation id"))?;
    // Descriptor IDs and order may change without changing the channel layout.
    let descriptors = if r.AudioChannelConfiguration.is_empty() {
        &a.AudioChannelConfiguration
    } else {
        &r.AudioChannelConfiguration
    };
    let mut channels: Vec<_> = descriptors
        .iter()
        .map(|d| (d.schemeIdUri.clone(), d.value.clone()))
        .collect();
    channels.sort_unstable();
    channels.dedup();
    Ok(Rendition {
        adaptation: a.id.clone(),
        id: id.clone(),
        codec: r.codecs.clone().or_else(|| a.codecs.clone()),
        mime: r.mimeType.clone().or_else(|| a.mimeType.clone()),
        width: r.width.or(a.width),
        height: r.height.or(a.height),
        sampling: r
            .audioSamplingRate
            .clone()
            .or_else(|| a.audioSamplingRate.clone()),
        channels,
        channel_count: r.numChannels,
        language: r.lang.clone().or_else(|| a.lang.clone()),
        scale: t.timescale.unwrap_or(1),
        offset: t.presentationTimeOffset.unwrap_or(0),
        initialized: t.initialization.is_some() || t.Initialization.is_some(),
    })
}

fn lookup<'a>(
    period: &'a Period,
    key: &Rendition,
    kind: fn(&AdaptationSet) -> bool,
) -> Result<Pair<'a>, DownloadError> {
    let mut candidates = period
        .adaptations
        .iter()
        .filter(|a| kind(a) && a.id == key.adaptation)
        .flat_map(|a| a.representations.iter().map(move |r| (a, r)))
        .filter(|(_, r)| r.id.as_ref() == Some(&key.id));
    let pair = candidates
        .next()
        .ok_or_else(|| invalid("selected track disappeared"))?;
    if candidates.next().is_some() {
        return Err(invalid("ambiguous track id"));
    }
    Ok(pair)
}

// dash-mpd's xs:duration parser multiplies unchecked u64 fields and accepts
// trailing junk. Reject unsafe fields before deserializing any snapshot.
pub(in crate::dash_downloader) fn parse_manifest(raw: &[u8]) -> Result<MPD, DownloadError> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(raw);
    let mut root_seen = false;
    loop {
        match reader.read_event().map_err(|_| invalid("malformed XML"))? {
            Event::Start(e) | Event::Empty(e) => {
                if !root_seen {
                    if e.local_name().as_ref() != b"MPD" {
                        return Err(invalid("expected MPD root"));
                    }
                    root_seen = true;
                }
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| invalid("malformed attribute"))?;
                    if !matches!(
                        attr.key.local_name().as_ref(),
                        b"availabilityTimeOffset"
                            | b"duration"
                            | b"maxSegmentDuration"
                            | b"maxSubsegmentDuration"
                            | b"mediaPresentationDuration"
                            | b"minBufferTime"
                            | b"minimumUpdatePeriod"
                            | b"skipAfter"
                            | b"start"
                            | b"starttime"
                            | b"suggestedPresentationDelay"
                            | b"timeShiftBufferDepth"
                    ) {
                        continue;
                    }
                    let text = attr
                        .decoded_and_normalized_value(
                            quick_xml::XmlVersion::Implicit1_0,
                            reader.decoder(),
                        )
                        .map_err(|_| invalid("invalid duration attribute"))?;
                    if let Some(value) = text.strip_prefix('P').or_else(|| text.strip_prefix("+P"))
                    {
                        validate_duration(value)?;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root_seen {
        return Err(invalid("missing MPD root"));
    }
    let xml = std::str::from_utf8(raw).map_err(|_| invalid("non-UTF8 manifest"))?;
    dash_mpd::parse(xml).map_err(|_| invalid("invalid manifest"))
}

fn validate_duration(mut value: &str) -> Result<(), DownloadError> {
    let bad = || invalid("unrecognized or overflowing duration");
    let mut time = false;
    let mut seconds = 0u64;
    let mut order = 0;
    if value.is_empty() {
        return Err(bad());
    }
    while !value.is_empty() {
        if let Some(rest) = value.strip_prefix('T') {
            if time || rest.is_empty() {
                return Err(bad());
            }
            time = true;
            value = rest;
        }
        let end = value.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
        let (digits, rest) = value.split_at_checked(end).ok_or_else(bad)?;
        let n = digits.parse::<u64>().map_err(|_| bad())?;
        value = rest;
        if let Some(fraction) = value.strip_prefix(['.', ',']) {
            let len = fraction
                .find(|c: char| !c.is_ascii_digit())
                .ok_or_else(bad)?;
            value = fraction.get(len..).ok_or_else(bad)?;
            // dash-mpd rounds down to nanosecond precision; permit a longer
            // decimal while retaining the checked integer arithmetic below.
            if len == 0 || !time || !value.starts_with('S') {
                return Err(bad());
            }
        }
        let (position, factor) = match (time, value.as_bytes().first()) {
            (false, Some(b'Y')) => (1, 365 * 86400),
            (false, Some(b'M')) => (2, 30 * 86400),
            (false, Some(b'W')) => (3, 7 * 86400),
            (false, Some(b'D')) => (4, 86400),
            (true, Some(b'H')) => (5, 3600),
            (true, Some(b'M')) => (6, 60),
            (true, Some(b'S')) => (7, 1),
            _ => return Err(bad()),
        };
        if order >= position {
            return Err(bad());
        }
        order = position;
        seconds = n
            .checked_mul(factor)
            .and_then(|s| seconds.checked_add(s))
            .ok_or_else(bad)?;
        value = value.get(1..).ok_or_else(bad)?;
    }
    Ok(())
}

// Reject timing/protection declarations even when they occur in extension
// elements or inheritance levels dash-mpd does not expose in its object model.
fn validate_xml(raw: &[u8]) -> Result<(), DownloadError> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(raw);
    loop {
        match reader.read_event().map_err(|_| invalid("malformed XML"))? {
            Event::Start(e) | Event::Empty(e) => {
                if matches!(
                    e.local_name().as_ref(),
                    b"ContentProtection"
                        | b"OutputProtection"
                        | b"UTCTiming"
                        | b"LeapSecondInformation"
                        | b"ProducerReferenceTime"
                ) {
                    return Err(invalid("protected media or external clock"));
                }
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| invalid("malformed attribute"))?;
                    let value = attr.value.as_ref();
                    match attr.key.local_name().as_ref() {
                        b"availabilityTimeOffset"
                            if std::str::from_utf8(value)
                                .ok()
                                .and_then(|s| s.parse::<f64>().ok())
                                != Some(0.0) =>
                        {
                            return Err(invalid("availability offset"));
                        }
                        b"availabilityTimeComplete" if !matches!(value, b"true" | b"1") => {
                            return Err(invalid("partial availability"));
                        }
                        b"availabilityStartTime"
                            if !std::str::from_utf8(value)
                                .is_ok_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok()) =>
                        {
                            return Err(invalid("ambiguous availability start time"));
                        }
                        b"timeShiftBufferDepth" if e.local_name().as_ref() != b"MPD" => {
                            return Err(invalid("track-specific time shift depth"));
                        }
                        _ => {}
                    }
                }
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

fn period(snapshot: &Snapshot) -> Result<&Period, DownloadError> {
    let (mpd, _, raw) = snapshot;
    validate_xml(raw)?;
    if !dynamic(mpd)
        && !mpd
            .mpdtype
            .as_deref()
            .unwrap_or("static")
            .eq_ignore_ascii_case("static")
    {
        return Err(invalid("unknown MPD type"));
    }
    let [period] = mpd.periods.as_slice() else {
        return Err(invalid("expected one Period"));
    };
    if period.href.is_some()
        || (dynamic(mpd) && (period.start.is_none() || mpd.availabilityStartTime.is_none()))
    {
        return Err(invalid("unknown Period start or availabilityStartTime"));
    }
    if period
        .adaptations
        .iter()
        .any(|a| is_video_adaptation(a) && is_audio_adaptation(a))
    {
        return Err(invalid("ambiguous audio/video adaptation"));
    }
    Ok(period)
}

fn template(period: &Period, (a, r): Pair<'_>) -> Result<SegmentTemplate, DownloadError> {
    if a.href.is_some()
        || r.href.is_some()
        || r.dependencyId.is_some()
        || r.SegmentList.is_some()
        || r.SegmentBase.is_some()
    {
        return Err(invalid("unsupported track addressing"));
    }
    merged_segment_template(period, a, r).ok_or_else(|| invalid("missing SegmentTemplate"))
}

impl Selection {
    pub(super) async fn choose(
        p: &DownloadParams,
        snapshot: &Snapshot,
    ) -> Result<Self, DownloadError> {
        let period = period(snapshot)?;
        let video = select_video(p, period).await?;
        let audio = period
            .adaptations
            .iter()
            .find(|a| is_audio_adaptation(a))
            .map(|a| {
                let r = a
                    .representations
                    .iter()
                    .max_by_key(|r| r.bandwidth.unwrap_or(0))
                    .ok_or_else(|| invalid("missing audio representation"))?;
                describe((a, r), &template(period, (a, r))?)
            })
            .transpose()?;
        let ast = snapshot
            .0
            .availabilityStartTime
            .ok_or_else(|| invalid("missing availabilityStartTime"))?;
        Ok(Self {
            period: period.id.clone(),
            start: period.start.unwrap_or_default(),
            epoch: (ast.timestamp(), ast.timestamp_subsec_nanos()),
            video: describe(video, &template(period, video)?)?,
            audio,
        })
    }

    pub(super) fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub(super) fn video_initialized(&self) -> bool {
        self.video.initialized
    }

    pub(super) fn audio_initialized(&self) -> Option<bool> {
        self.audio.as_ref().map(|audio| audio.initialized)
    }

    pub(super) fn plan(
        &self,
        snapshot: &Snapshot,
        video_start: Option<u64>,
        audio_start: Option<u64>,
    ) -> Result<Plan, DownloadError> {
        let (mpd, base, _) = snapshot;
        let period = period(snapshot)?;
        if period.id != self.period
            || period.start.unwrap_or_default() != self.start
            || mpd
                .availabilityStartTime
                .is_some_and(|ast| (ast.timestamp(), ast.timestamp_subsec_nanos()) != self.epoch)
            || self.audio.is_some() != period.adaptations.iter().any(is_audio_adaptation)
        {
            return Err(invalid("Period or track set changed"));
        }
        let clock = if dynamic(mpd) {
            let ast = mpd
                .availabilityStartTime
                .ok_or_else(|| invalid("missing availabilityStartTime"))?;
            Some(Clock {
                origin: timeline::timestamp(ast) + self.start.as_nanos() as i128,
                now: timeline::timestamp(chrono::Utc::now()),
                depth: mpd.timeShiftBufferDepth,
            })
        } else {
            None
        };
        let build = |key: &Rendition, kind: fn(&AdaptationSet) -> bool, start| {
            let pair = lookup(period, key, kind)?;
            let template = template(period, pair)?;
            if &describe(pair, &template)? != key {
                return Err(invalid("track format or time origin changed"));
            }
            TrackPlan::new(mpd, base, period, pair, template, clock.as_ref(), start)
        };
        Ok(Plan {
            video: build(&self.video, is_video_adaptation, video_start)?,
            audio: self
                .audio
                .as_ref()
                .map(|a| build(a, is_audio_adaptation, audio_start))
                .transpose()?,
            interval: clock.map(|_| {
                mpd.minimumUpdatePeriod
                    .unwrap_or(Duration::from_secs(5))
                    .clamp(Duration::from_secs(1), Duration::from_secs(30))
            }),
        })
    }
}

pub(super) struct Plan {
    pub video: TrackPlan,
    pub audio: Option<TrackPlan>,
    pub interval: Option<Duration>,
}

pub(super) struct TrackPlan {
    pub window: Vec<Unit>,
    pub init: Option<DashSegment>,
    pub scale: u64,
    pub offset: u64,
    base: String,
    media: String,
    id: String,
    bandwidth: u64,
}

// Bound printf expansion before calling the shared VOD template formatter.
fn check_template(
    text: &str,
    media: bool,
    id: &str,
    bandwidth: Option<u64>,
) -> Result<(), DownloadError> {
    let mut rest = text;
    let mut dynamic = false;
    let mut size = text.len();
    while let Some((_, token)) = rest.split_once('$') {
        let (token, tail) = token
            .split_once('$')
            .ok_or_else(|| invalid("open template token"))?;
        rest = tail;
        if token.is_empty() {
            continue;
        }
        let (key, width) = match token.split_once('%') {
            None => (token, 0),
            Some((name, format)) => {
                let width = format
                    .strip_suffix('d')
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|&n| n <= 32)
                    .ok_or_else(|| invalid("numeric format"))?;
                (name, width)
            }
        };
        match key {
            "Number" | "Time" if media => dynamic = true,
            "Bandwidth" if bandwidth.is_some() => {}
            "RepresentationID" if width == 0 => size = size.saturating_add(id.len()),
            _ => return Err(invalid("unsupported template token")),
        }
        size = size.saturating_add(32);
    }
    if text.is_empty() || (media && !dynamic) || size > 32 * 1024 {
        return Err(invalid("invalid template length or addressing"));
    }
    Ok(())
}

impl TrackPlan {
    fn new(
        mpd: &MPD,
        url: &str,
        period: &Period,
        (a, r): Pair<'_>,
        t: SegmentTemplate,
        clock: Option<&Clock>,
        committed_start: Option<u64>,
    ) -> Result<Self, DownloadError> {
        let duration = period.duration.or_else(|| {
            mpd.mediaPresentationDuration?
                .checked_sub(period.start.unwrap_or_default())
        });
        let window = timeline::expand_after(&t, duration, clock, committed_start)?;
        let base = resolve_base_url(url, mpd, period, a, r)?;
        let id = r.id.as_deref().ok_or_else(|| invalid("missing track id"))?;
        let media = t.media.ok_or_else(|| invalid("missing media template"))?;
        check_template(&media, true, id, r.bandwidth)?;
        let bandwidth = r.bandwidth.unwrap_or(0);
        let init = match (t.initialization, t.Initialization) {
            (Some(src), _) => Some((src, None)),
            (None, Some(e)) => Some((
                e.sourceURL.ok_or_else(|| invalid("missing init source"))?,
                e.range,
            )),
            (None, None) => None,
        }
        .map(|(src, range)| -> Result<_, DownloadError> {
            check_template(&src, false, id, r.bandwidth)?;
            if range
                .as_deref()
                .is_some_and(|s| parse_byte_range(s).is_none())
            {
                return Err(invalid("invalid init range"));
            }
            let url = join_base(
                &base,
                &resolve_url_template(&src, id, bandwidth, None, None),
            )?;
            Ok(DashSegment {
                url,
                range,
                time: None,
                number: None,
                rewritten: None,
            })
        })
        .transpose()?;
        Ok(Self {
            window,
            init,
            scale: t.timescale.unwrap_or(1),
            offset: t.presentationTimeOffset.unwrap_or(0),
            base,
            media,
            id: id.to_owned(),
            bandwidth,
        })
    }

    pub(super) async fn pending(
        &self,
        p: &DownloadParams,
        snapshot: &Snapshot,
        track: SegmentTrack,
        next: Option<u64>,
    ) -> Result<Vec<(Unit, Option<DashSegment>)>, DownloadError> {
        let units = &self.window;
        let start = units.partition_point(|u| Some(u.end) <= next);
        let pending = &units[start..];
        if pending.first().is_some_and(|u| Some(u.start) < next) {
            return Err(invalid("segment crosses committed boundary"));
        }
        let mut segments = Vec::with_capacity(pending.len());
        let mut budget = 32usize * 1024 * 1024;
        for u in pending {
            let number = Some(u.number);
            let time = Some(u.start);
            let url = join_base(
                &self.base,
                &resolve_url_template(&self.media, &self.id, self.bandwidth, number, time),
            )?;
            budget = budget
                .checked_sub(url.len())
                .ok_or_else(|| invalid("excessive URL expansion"))?;
            segments.push(DashSegment {
                url,
                range: None,
                number,
                time,
                rewritten: None,
            });
        }
        let mut filtered = filter_segments(
            p.interceptor.as_ref(),
            &p.cancel_token,
            &crate::intercept::ctx::task_ctx(p, crate::url_kind::ProtocolKind::Dash),
            &crate::intercept::ActivityNotes::of(p),
            crate::intercept_port::InterceptStage::LiveSegments,
            track,
            &snapshot.1,
            0,
            Some(self.id.clone()),
            &snapshot.2,
            segments,
        )
        .await?
        .into_iter()
        .peekable();
        Ok(pending
            .iter()
            .map(|&unit| (unit, filtered.next_if(|s| s.time == Some(unit.start))))
            .collect())
    }
}

#[cfg(test)]
mod duration_tests {
    use super::*;

    #[test]
    fn long_decimal_duration_keeps_nanosecond_precision_and_overflow_guard() {
        let input = br#"<MPD mediaPresentationDuration="PT653.4613333333333S"><Period/></MPD>"#;
        let mpd = parse_manifest(input).unwrap();
        assert_eq!(
            mpd.mediaPresentationDuration,
            Some(Duration::new(653, 461_333_333))
        );
        for value in [
            "T18446744073709551615.1H",
            "T18446744073709551615H",
            "T18446744073709551615S1S",
            "18446744073709551615D",
            "DT1S",
            "T653.S",
        ] {
            assert!(validate_duration(value).is_err(), "{value}");
        }
    }
}
