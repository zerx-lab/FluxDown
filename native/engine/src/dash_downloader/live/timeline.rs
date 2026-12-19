//! All cursors are absolute media ticks, never segment numbers or URLs.
use super::{DownloadError, invalid};
use std::time::Duration;

const LIMIT: u64 = 10_000;
const NS: i128 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unit {
    pub start: u64,
    pub end: u64,
    pub number: u64,
}

pub(super) struct Clock {
    pub origin: i128,
    pub now: i128,
    pub depth: Option<Duration>,
}

pub(super) fn timestamp(time: chrono::DateTime<chrono::Utc>) -> i128 {
    i128::from(time.timestamp()) * NS + i128::from(time.timestamp_subsec_nanos())
}

// i128 has ample room for any signed difference of two u64 ticks times 10^9.
// Round *up* even before the presentation offset: never request a partial unit.
pub(super) fn presentation(tick: u64, offset: u64, scale: u64) -> i128 {
    let ns = (i128::from(tick) - i128::from(offset)) * NS;
    let divisor = i128::from(scale);
    // Rust truncates toward zero, already the ceiling for negative numerators.
    if ns > 0 {
        (ns + divisor - 1) / divisor
    } else {
        ns / divisor
    }
}

fn overflow() -> DownloadError {
    invalid("timeline overflow or excessive segment count")
}

fn valid_timeline(scale: u64, entries: usize) -> bool {
    scale != 0 && entries != 0 && entries <= LIMIT as usize
}

fn valid_interval(start: u64, previous_end: u64, duration: u64, partial: bool) -> bool {
    duration != 0 && start >= previous_end && !partial
}

fn period_end(nanos: u128, scale: u64, offset: u64) -> Option<u64> {
    let product = nanos.checked_mul(u128::from(scale))?;
    let ticks = product.div_ceil(NS as u128);
    if ticks > u128::from(u64::MAX) {
        return None;
    }
    offset.checked_add(ticks as u64)
}

enum RepeatError {
    Invalid,
    Unbounded,
    Empty,
    Overlap,
}

// Only an explicit successor requires an exact fit. A Period can end mid-segment.
fn repeat_count(
    repeat: i64,
    start: u64,
    duration: u64,
    boundary: Option<u64>,
    successor: bool,
) -> Result<u64, RepeatError> {
    if repeat >= 0 {
        return Ok(repeat as u64 + 1);
    }
    if repeat != -1 {
        return Err(RepeatError::Invalid);
    }
    let Some(end) = boundary else {
        return Err(RepeatError::Unbounded);
    };
    if end <= start {
        return Err(RepeatError::Empty);
    }
    let span = end - start;
    if successor && !span.is_multiple_of(duration) {
        return Err(RepeatError::Overlap);
    }
    Ok(span.div_ceil(duration))
}

fn run_bounds(total: u64, start: u64, duration: u64, count: u64) -> Option<(u64, u64)> {
    let new_total = total.checked_add(count)?;
    if new_total > LIMIT {
        return None;
    }
    let span = count.checked_mul(duration)?;
    let end = start.checked_add(span)?;
    Some((new_total, end))
}

fn run_number(number: u64, count: u64, successor: bool) -> Option<u64> {
    number.checked_add(if successor { count } else { count - 1 })
}

enum Availability {
    Future,
    Expired,
    Ready,
}

fn availability(available: i128, now: i128, depth: Option<i128>) -> Availability {
    if available > now {
        return Availability::Future;
    }
    if let Some(depth) = depth
        && available + depth <= now
    {
        return Availability::Expired;
    }
    Availability::Ready
}

pub(super) fn expand(
    template: &dash_mpd::SegmentTemplate,
    duration: Option<Duration>,
    clock: Option<&Clock>,
) -> Result<Vec<Unit>, DownloadError> {
    let scale = template.timescale.unwrap_or(1);
    let offset = template.presentationTimeOffset.unwrap_or(0);
    let entries = &template
        .SegmentTimeline
        .as_ref()
        .ok_or_else(|| invalid("missing SegmentTimeline"))?
        .segments;
    if !valid_timeline(scale, entries.len()) {
        return Err(invalid("invalid timescale or timeline length"));
    }
    let cutoff = duration
        .map(|period| period_end(period.as_nanos(), scale, offset).ok_or_else(overflow))
        .transpose()?;
    // Validate the entire compressed timeline before allocating or expanding any run.
    let mut runs = Vec::with_capacity(entries.len());
    let mut total = 0u64;
    let mut previous_end = 0;
    let mut number = template.startNumber.unwrap_or(1);
    for (index, entry) in entries.iter().enumerate() {
        let start = entry.t.unwrap_or(previous_end);
        if !valid_interval(start, previous_end, entry.d, entry.k.is_some()) {
            return Err(invalid("overlap, partial segment or zero duration"));
        }
        if let Some(n) = entry.n {
            if index > 0 && n < number {
                return Err(invalid("segment numbering moved backwards"));
            }
            number = n;
        }
        let repeat = entry.r.unwrap_or(0);
        let next = entries.get(index + 1);
        let boundary = if repeat == -1 && next.is_none() {
            cutoff
        } else {
            next.and_then(|s| s.t)
        };
        let count =
            repeat_count(repeat, start, entry.d, boundary, next.is_some()).map_err(|error| {
                match error {
                    RepeatError::Invalid => invalid("invalid repeat count"),
                    RepeatError::Unbounded => invalid("unbounded repeat"),
                    RepeatError::Empty => invalid("invalid repeat boundary"),
                    RepeatError::Overlap => invalid("overlapping repeat boundary"),
                }
            })?;
        (total, previous_end) = run_bounds(total, start, entry.d, count).ok_or_else(overflow)?;
        runs.push((start, number, entry.d, count));
        number = run_number(number, count, next.is_some()).ok_or_else(overflow)?;
    }
    let mut units = Vec::with_capacity(total as usize);
    for (base, number, duration, count) in runs {
        for i in 0..count {
            let start = base + i * duration;
            // The Period is half-open; keep a final segment that straddles its end.
            if cutoff.is_some_and(|limit| start >= limit) {
                return Ok(units);
            }
            let end = start + duration;
            if let Some(clock) = clock {
                let available = clock.origin + presentation(end, offset, scale);
                let depth = clock.depth.map(|d| d.as_nanos() as i128);
                match availability(available, clock.now, depth) {
                    Availability::Future => return Ok(units),
                    Availability::Expired => continue,
                    Availability::Ready => {}
                }
            }
            units.push(Unit {
                start,
                end,
                number: number + i,
            });
        }
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(s: &str) -> dash_mpd::SegmentTemplate {
        let xml = format!(
            r#"<MPD><Period><SegmentTemplate timescale="3" presentationTimeOffset="5"><SegmentTimeline>{s}</SegmentTimeline></SegmentTemplate></Period></MPD>"#
        );
        dash_mpd::parse(&xml)
            .unwrap()
            .periods
            .remove(0)
            .SegmentTemplate
            .unwrap()
    }

    #[test]
    fn rounding_expiry_and_static_tail_use_absolute_ticks() {
        let input = template(r#"<S t="2" d="1" r="5"/>"#);
        let mut clock = Clock {
            origin: 7,
            now: 333_333_340,
            depth: Some(Duration::from_secs(1)),
        };
        let window = expand(&input, None, Some(&clock)).unwrap();
        assert_eq!(window.iter().map(|u| u.end).collect::<Vec<_>>(), [3, 4, 5]);
        clock.now += 1;
        let next = expand(&input, None, Some(&clock)).unwrap();
        assert_eq!(next.iter().map(|u| u.number).collect::<Vec<_>>(), [2, 3, 4]);
        let tail = expand(&input, None, None).unwrap();
        assert_eq!(tail.last().unwrap().end, 8);
    }

    #[test]
    fn signed_rounding_never_exposes_an_incomplete_segment() {
        let input = template(r#"<S t="2" d="1" r="1"/>"#);
        let mut clock = Clock {
            origin: 0,
            now: -666_666_667,
            depth: None,
        };
        assert!(expand(&input, None, Some(&clock)).unwrap().is_empty());
        clock.now += 1;
        assert_eq!(
            expand(&input, None, Some(&clock)).unwrap(),
            [Unit {
                start: 2,
                end: 3,
                number: 1,
            }]
        );
        assert_eq!(presentation(0, u64::MAX, u64::MAX), -NS);
        assert_eq!(presentation(u64::MAX, 0, u64::MAX), NS);
        assert_eq!(presentation(1, 0, u64::MAX), 1);
    }

    #[test]
    fn explicit_repeats_stop_at_period_end_but_keep_a_partial_tail() {
        let input = template(r#"<S t="5" d="2" r="2"/><S t="11" d="2"/>"#);
        let exact = expand(&input, Some(Duration::from_secs(2)), None).unwrap();
        let partial = expand(&input, Some(Duration::from_millis(1500)), None).unwrap();
        assert_eq!(exact, partial);
        assert_eq!(exact.len(), 3);
        assert_eq!(exact.last().unwrap().end, 11);
    }

    #[test]
    fn period_rounds_up_without_wrapping_ticks_or_segment_numbers() {
        let input = template(r#"<S t="5" d="2" r="-1"/>"#);
        let partial = Duration::from_nanos(666_666_667);
        let window = expand(&input, Some(partial), None).unwrap();
        assert_eq!(window.last().unwrap().end, 9);
        assert!(expand(&input, Some(Duration::MAX), None).is_err());
        let mut huge = input;
        huge.timescale = Some(u64::MAX);
        assert!(expand(&huge, Some(Duration::MAX), None).is_err());
        assert!(expand(&huge, Some(Duration::from_secs(1)), None).is_err());
        let last = template(r#"<S n="18446744073709551615" d="1"/>"#);
        assert_eq!(expand(&last, None, None).unwrap()[0].number, u64::MAX);
    }

    #[test]
    fn finite_repeats_only_with_checked_counts_numbers_and_endpoints() {
        for s in [
            r#"<S d="1" r="-1"/>"#,
            r#"<S d="1" r="-1"/><S d="2"/>"#,
            r#"<S t="4" d="1" r="-1"/><S t="4" d="2"/>"#,
            r#"<S t="4" d="1" r="-1"/><S t="3" d="2"/>"#,
            r#"<S n="18446744073709551615" d="1"/><S d="1"/>"#,
            r#"<S d="1" r="9223372036854775807"/>"#,
            r#"<S d="0"/>"#,
            r#"<S d="1" r="-2"/>"#,
            r#"<S d="1" r="9999"/><S d="1"/>"#,
            r#"<S d="2" r="-1"/><S t="3" d="1"/>"#,
            r#"<S t="18446744073709551615" d="1"/>"#,
            r#"<S n="18446744073709551615" d="1" r="1"/>"#,
            r#"<S d="18446744073709551615" r="2"/>"#,
        ] {
            assert!(expand(&template(s), None, None).is_err(), "{s}");
        }
        let valid = template(r#"<S t="5" d="2" r="-1"/><S t="9" d="3" r="-1"/>"#);
        let window = expand(&valid, Some(Duration::from_secs(2)), None).unwrap();
        assert_eq!(
            window.iter().map(|u| u.start).collect::<Vec<_>>(),
            [5, 7, 9]
        );
        let max = template(r#"<S d="1" r="9999"/>"#);
        assert_eq!(expand(&max, None, None).unwrap().last().unwrap().end, LIMIT);
    }
}
