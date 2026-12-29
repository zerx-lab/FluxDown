//! 登录自启动与运行期托盘宿主的宽限期决策（纯状态，副作用由控制器执行）。

use std::time::{Duration, Instant};

use fluxdown_protocol::TrayUnavailableReason;

use super::TrayAvailability;

/// 等待托盘宿主出现的上限；覆盖启动时桌面面板晚于 agent 的情况。
#[cfg(not(test))]
pub(super) const TRAY_GRACE: Duration = Duration::from_secs(5);
#[cfg(test)]
pub(super) const TRAY_GRACE: Duration = Duration::from_millis(100);

/// 登录阶段的最终开窗动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoginAction {
    StayInTray,
    LaunchMinimized,
}

/// 一次性的登录意图与等待宿主出现的宽限。
///
/// 运行期宿主消失不需要这里处理：`ShellState::effective_status` 在进程内托盘曾可用时
/// 保持 `resident`，从而暂停非驻留空闲退出并等待宿主恢复；这里只决定登录首轮开窗。
#[derive(Debug)]
pub(super) struct TrayStartup {
    login_pending: bool,
    deadline: Option<Instant>,
}

impl TrayStartup {
    pub(super) fn new(autostart: bool) -> Self {
        Self {
            login_pending: autostart,
            deadline: None,
        }
    }

    /// 当前登录宽限的截止时刻。
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// 应用最新外壳状态，返回至多一次登录开窗动作。
    ///
    /// 到期同拍优先采用已收到的有效托盘状态；重复的 `NoHost` 不续期。
    pub(super) fn advance(
        &mut self,
        now: Instant,
        watching: bool,
        availability: TrayAvailability,
        close_to_tray: bool,
        ui_claimed: bool,
        quitting: bool,
    ) -> Option<LoginAction> {
        if quitting {
            self.login_pending = false;
            self.deadline = None;
            return None;
        }
        if !self.login_pending {
            // 登录意图已落定：运行期宿主变化不补开窗口、不续登录宽限。
            return None;
        }
        let visible_now = availability == TrayAvailability::Available && close_to_tray;
        if ui_claimed {
            self.login_pending = false;
            self.deadline = None;
            return None;
        }
        if visible_now {
            return Some(self.finish_login(LoginAction::StayInTray));
        }
        let host_waiting = watching
            && availability == TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
        if host_waiting && close_to_tray {
            let deadline = *self.deadline.get_or_insert(now + TRAY_GRACE);
            if now < deadline {
                return None;
            }
        }
        Some(self.finish_login(LoginAction::LaunchMinimized))
    }

    fn finish_login(&mut self, action: LoginAction) -> LoginAction {
        self.login_pending = false;
        self.deadline = None;
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AVAILABLE: TrayAvailability = TrayAvailability::Available;
    const NO_HOST: TrayAvailability = TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
    const INIT_FAILED: TrayAvailability =
        TrayAvailability::Unavailable(TrayUnavailableReason::InitFailed);
    const NO_DISPLAY: TrayAvailability =
        TrayAvailability::Unavailable(TrayUnavailableReason::NoDisplay);

    #[test]
    fn host_ready_immediately_or_within_grace_stays_in_tray_once() {
        let start = Instant::now();
        for (name, arrival) in [
            ("ready", None),
            ("early", Some(TRAY_GRACE / 10)),
            ("late", Some(TRAY_GRACE * 8 / 10)),
            ("deadline", Some(TRAY_GRACE)),
        ] {
            let mut startup = TrayStartup::new(true);
            match arrival {
                None => {
                    assert_eq!(
                        startup.advance(start, true, AVAILABLE, true, false, false),
                        Some(LoginAction::StayInTray),
                        "{name}"
                    );
                }
                Some(delay) => {
                    assert_eq!(
                        startup.advance(start, true, NO_HOST, true, false, false),
                        None
                    );
                    assert_eq!(startup.deadline(), Some(start + TRAY_GRACE));
                    assert_eq!(
                        startup.advance(start + delay, true, AVAILABLE, true, false, false),
                        Some(LoginAction::StayInTray),
                        "{name}"
                    );
                    assert_eq!(
                        startup.advance(
                            start + TRAY_GRACE + Duration::from_secs(1),
                            true,
                            AVAILABLE,
                            true,
                            false,
                            false
                        ),
                        None
                    );
                }
            }
            assert!(!startup.login_pending);
            assert_eq!(startup.deadline(), None);
        }
    }

    #[test]
    fn missing_host_until_deadline_launches_minimized_exactly_once() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        assert_eq!(
            startup.advance(start, true, NO_HOST, true, false, false),
            None
        );
        let deadline = start + TRAY_GRACE;
        assert_eq!(
            startup.advance(
                deadline - Duration::from_millis(1),
                true,
                NO_HOST,
                true,
                false,
                false
            ),
            None
        );
        assert_eq!(startup.deadline(), Some(deadline));
        assert_eq!(
            startup.advance(deadline, true, NO_HOST, true, false, false),
            Some(LoginAction::LaunchMinimized)
        );
        assert_eq!(startup.deadline(), None);
        // 之后宿主才出现：不重复开窗，也不关窗。
        assert_eq!(
            startup.advance(
                deadline + Duration::from_secs(1),
                true,
                AVAILABLE,
                true,
                false,
                false
            ),
            None
        );
    }

    #[test]
    fn preference_off_no_display_init_failed_or_unwatched_launch_immediately() {
        let now = Instant::now();
        for (watching, availability, close_to_tray) in [
            (true, NO_HOST, false),
            (true, NO_DISPLAY, true),
            (true, INIT_FAILED, true),
            (false, NO_HOST, true),
        ] {
            let mut startup = TrayStartup::new(true);
            assert_eq!(
                startup.advance(now, watching, availability, close_to_tray, false, false),
                Some(LoginAction::LaunchMinimized),
                "{watching:?} {availability:?} {close_to_tray}"
            );
            assert_eq!(startup.deadline(), None);
        }
    }

    #[test]
    fn manual_start_never_launches_a_window() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(false);
        assert_eq!(
            startup.advance(start, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(start + TRAY_GRACE * 2, true, AVAILABLE, true, false, false),
            None
        );
    }

    #[test]
    fn ui_claim_during_wait_consumes_login_intent_even_after_disconnect() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        assert_eq!(
            startup.advance(start, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(
            startup.advance(start + TRAY_GRACE / 2, true, NO_HOST, true, true, false),
            None
        );
        // 界面又断开（ui_claimed 仍为历史标记）或宿主迟到，都不再自动开窗。
        assert_eq!(
            startup.advance(start + TRAY_GRACE, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(
            startup.advance(start + TRAY_GRACE, true, AVAILABLE, true, false, false),
            None
        );
    }

    #[test]
    fn quit_cancels_pending_login_wait() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        assert_eq!(
            startup.advance(start, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(
            startup.advance(start + TRAY_GRACE / 2, true, NO_HOST, true, false, true),
            None
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(start + TRAY_GRACE, true, NO_HOST, true, false, false),
            None
        );
    }

    #[test]
    fn repeated_no_host_does_not_extend_the_deadline() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        assert_eq!(
            startup.advance(start, true, NO_HOST, true, false, false),
            None
        );
        let deadline = start + TRAY_GRACE;
        for step in 1..5 {
            let elapsed = TRAY_GRACE * step / 10;
            assert_eq!(
                startup.advance(start + elapsed, true, NO_HOST, true, false, false),
                None
            );
            assert_eq!(startup.deadline(), Some(deadline));
        }
    }

    #[test]
    fn runtime_host_loss_does_not_schedule_anything_after_login() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        // 登录完成：托盘可见。
        assert_eq!(
            startup.advance(start, true, AVAILABLE, true, false, false),
            Some(LoginAction::StayInTray)
        );
        // 运行期宿主消失与恢复都不再有期限、不补开窗。
        let lost = start + Duration::from_secs(10);
        assert_eq!(
            startup.advance(lost, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(
                lost + TRAY_GRACE + Duration::from_secs(60),
                true,
                NO_HOST,
                true,
                false,
                false
            ),
            None
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(
                lost + TRAY_GRACE + Duration::from_secs(61),
                true,
                AVAILABLE,
                true,
                false,
                false
            ),
            None
        );
    }

    #[test]
    fn preference_turned_off_during_wait_launches_minimized_immediately() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        assert_eq!(
            startup.advance(start, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(
            startup.advance(start + TRAY_GRACE / 2, true, NO_HOST, false, false, false),
            Some(LoginAction::LaunchMinimized)
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(start + TRAY_GRACE / 2, true, NO_HOST, true, false, false),
            None
        );
    }

    #[test]
    fn preference_off_or_init_failed_during_login_launches_minimized_immediately() {
        let now = Instant::now();
        for (availability, close_to_tray) in [(NO_HOST, false), (INIT_FAILED, true)] {
            let mut startup = TrayStartup::new(true);
            assert_eq!(
                startup.advance(now, true, availability, close_to_tray, false, false),
                Some(LoginAction::LaunchMinimized)
            );
            assert_eq!(startup.deadline(), None);
        }
    }
}
