#[derive(Clone, Copy)]
pub(super) enum SiteAdmission {
    Busy,
    Wait,
    Start,
}

pub(super) const fn cooldown_seconds() -> u64 {
    1
}

pub(super) fn site_admission(
    source_fetching: bool,
    site_fetching: bool,
    cooldown_remaining_ns: u128,
) -> SiteAdmission {
    if source_fetching || site_fetching {
        SiteAdmission::Busy
    } else if cooldown_remaining_ns > 0 {
        SiteAdmission::Wait
    } else {
        SiteAdmission::Start
    }
}

pub(super) fn due_deadline(
    now: i64,
    last_fetch: i64,
    interval: i64,
    enabled: bool,
    fetching: bool,
) -> Option<i128> {
    let deadline = last_fetch as i128 + interval as i128;
    if enabled && !fetching && deadline <= now as i128 {
        Some(deadline)
    } else {
        None
    }
}
