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
    -(-ns).div_euclid(i128::from(scale))
}

fn overflow() -> DownloadError {
    invalid("timeline overflow or excessive segment count")
}

fn period_end(duration: Duration, scale: u64, offset: u64) -> Result<u64, DownloadError> {
    let ticks = duration
        .as_nanos()
        .checked_mul(u128::from(scale))
        .ok_or_else(overflow)?
        .div_ceil(NS as u128);
    u64::try_from(ticks)
        .ok()
        .and_then(|n| n.checked_add(offset))
        .ok_or_else(overflow)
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
    if scale == 0 || entries.is_empty() || entries.len() > LIMIT as usize {
        return Err(invalid("invalid timescale or timeline length"));
    }
    // Validate the entire compressed timeline before allocating or expanding any run.
    let mut runs = Vec::with_capacity(entries.len());
    let mut total = 0u64;
    let mut previous_end = 0;
    let mut number = template.startNumber.unwrap_or(1);
    for (index, entry) in entries.iter().enumerate() {
        let start = entry.t.unwrap_or(previous_end);
        if entry.d == 0 || start < previous_end || entry.k.is_some() {
            return Err(invalid("overlap, partial segment or zero duration"));
        }
        if let Some(n) = entry.n {
            if index > 0 && n < number {
                return Err(invalid("segment numbering moved backwards"));
            }
            number = n;
        }
        let count = match entry.r.unwrap_or(0) {
            n if n >= 0 => n as u64 + 1,
            -1 => {
                let next = entries.get(index + 1);
                let end = if let Some(next) = next {
                    next.t.ok_or_else(|| invalid("unbounded repeat"))?
                } else {
                    period_end(
                        duration.ok_or_else(|| invalid("unbounded repeat"))?,
                        scale,
                        offset,
                    )?
                };
                let span = end
                    .checked_sub(start)
                    .filter(|&n| n > 0)
                    .ok_or_else(|| invalid("invalid repeat boundary"))?;
                if next.is_some() && span % entry.d != 0 {
                    return Err(invalid("overlapping repeat boundary"));
                }
                span.div_ceil(entry.d)
            }
            _ => return Err(invalid("invalid repeat count")),
        };
        total = total
            .checked_add(count)
            .filter(|&n| n <= LIMIT)
            .ok_or_else(overflow)?;
        previous_end = count
            .checked_mul(entry.d)
            .and_then(|n| start.checked_add(n))
            .ok_or_else(overflow)?;
        runs.push((start, number, entry.d, count));
        let last = number.checked_add(count - 1).ok_or_else(overflow)?;
        if index + 1 < entries.len() {
            number = last.checked_add(1).ok_or_else(overflow)?;
        }
    }
    let mut units = Vec::with_capacity(total as usize);
    for (base, number, duration, count) in runs {
        for i in 0..count {
            let start = base + i * duration;
            let end = start + duration;
            if let Some(clock) = clock {
                let available = clock.origin + presentation(end, offset, scale);
                if available > clock.now {
                    return Ok(units);
                }
                if clock
                    .depth
                    .is_some_and(|d| available + d.as_nanos() as i128 <= clock.now)
                {
                    continue;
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
    fn finite_repeats_only_with_checked_counts_numbers_and_endpoints() {
        for s in [
            r#"<S d="1" r="-1"/>"#,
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
