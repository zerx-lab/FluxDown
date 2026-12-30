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
    scale != 0 && entries != 0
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

fn run_end(start: u64, duration: u64, count: u64) -> Option<u64> {
    start.checked_add(count.checked_mul(duration)?)
}

fn run_number(number: u64, count: u64, successor: bool) -> Option<u64> {
    number.checked_add(if successor { count } else { count - 1 })
}

// The segment count may be huge (e.g. a repeated historical timeline), but
// monotonic predicates allow us to trim a compressed run in O(log count).
fn first_matching(count: u64, mut predicate: impl FnMut(u64) -> bool) -> u64 {
    let (mut lo, mut hi) = (0, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if predicate(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

#[cfg(test)]
pub(super) fn expand(
    template: &dash_mpd::SegmentTemplate,
    duration: Option<Duration>,
    clock: Option<&Clock>,
) -> Result<Vec<Unit>, DownloadError> {
    expand_after(template, duration, clock, None)
}

pub(super) fn expand_after(
    template: &dash_mpd::SegmentTemplate,
    duration: Option<Duration>,
    clock: Option<&Clock>,
    committed_start: Option<u64>,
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
    // Walk the complete compressed timeline for overlap and overflow checks,
    // even when every segment in a run is expired or already committed.
    let mut units = Vec::new();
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
        previous_end = run_end(start, entry.d, count).ok_or_else(overflow)?;
        let next_number = run_number(number, count, next.is_some()).ok_or_else(overflow)?;
        let segment_start = |i: u64| start + i * entry.d;
        let segment_end = |i: u64| segment_start(i) + entry.d;
        // Keep the last committed interval for the unchanged-duration check.
        // All older intervals can be pruned without expanding their repeats.
        let mut first = committed_start.map_or(0, |cursor| {
            first_matching(count, |i| segment_end(i) > cursor)
        });
        let mut last = cutoff.map_or(count, |limit| {
            first_matching(count, |i| segment_start(i) >= limit)
        });
        if let Some(clock) = clock {
            let available = |i| clock.origin + presentation(segment_end(i), offset, scale);
            if let Some(depth) = clock.depth {
                first = first.max(first_matching(count, |i| {
                    available(i) + depth.as_nanos() as i128 > clock.now
                }));
            }
            last = last.min(first_matching(count, |i| available(i) > clock.now));
        }
        let retained = last.saturating_sub(first);
        if retained > LIMIT - units.len() as u64 {
            return Err(overflow());
        }
        for i in first..last {
            units.push(Unit {
                start: segment_start(i),
                end: segment_end(i),
                number: number + i,
            });
        }
        number = next_number;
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
    fn long_history_is_pruned_before_counting_pending_units() {
        let compressed = template(r#"<S d="1" r="20000"/>"#);
        let explicit = template(&r#"<S d="1"/>"#.repeat(20_001));
        for input in [compressed, explicit] {
            assert!(expand(&input, None, None).is_err());
            let window = expand_after(&input, None, None, Some(19_999)).unwrap();
            assert_eq!(
                window,
                [
                    Unit {
                        start: 19_999,
                        end: 20_000,
                        number: 20_000
                    },
                    Unit {
                        start: 20_000,
                        end: 20_001,
                        number: 20_001
                    },
                ]
            );
            let clock = Clock {
                origin: 0,
                now: presentation(20_001, 5, 3),
                depth: Some(Duration::from_secs(1)),
            };
            let window = expand_after(&input, None, Some(&clock), None).unwrap();
            assert_eq!(window.len(), 3);
            assert_eq!(window.last().unwrap().number, 20_001);
        }
    }

    #[test]
    fn huge_future_repeat_only_expands_the_available_window_but_checks_overflow() {
        let clock = Clock {
            origin: 0,
            now: 0,
            depth: None,
        };
        let input = template(r#"<S d="1" r="999999999"/>"#);
        let window = expand_after(&input, None, Some(&clock), None).unwrap();
        assert_eq!(window.len(), 5);
        let overflow = template(r#"<S d="1" r="999999999"/><S t="18446744073709551615" d="1"/>"#);
        assert!(expand_after(&overflow, None, Some(&clock), Some(999_999_999)).is_err());
        let overlap = template(r#"<S d="1" r="999999999"/><S t="5" d="1"/>"#);
        assert!(expand_after(&overlap, None, Some(&clock), Some(999_999_999)).is_err());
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
