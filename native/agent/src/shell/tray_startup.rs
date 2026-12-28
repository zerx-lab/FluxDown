//! 登录自启动与运行期托盘宿主的宽限期决策（纯状态，副作用由控制器执行）。

use std::time::{Duration, Instant};

use fluxdown_protocol::TrayUnavailableReason;

use super::TrayAvailability;

/// 等待托盘宿主出现的上限；覆盖启动时桌面面板晚于 agent 的情况。
pub(super) const TRAY_GRACE: Duration = Duration::from_secs(5);

/// 登录阶段的最终开窗动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoginAction {
    StayInTray,
    LaunchMinimized,
}

/// 一次性的登录意图与运行期宿主丢失后的短暂恢复宽限。
#[derive(Debug)]
pub(super) struct TrayStartup {
    login_pending: bool,
    deadline: Option<Instant>,
    was_visible: bool,
}

impl TrayStartup {
    pub(super) fn new(autostart: bool) -> Self {
        Self {
            login_pending: autostart,
            deadline: None,
            was_visible: false,
        }
    }

    /// 当前等待（登录宽限或运行期恢复宽限）的截止时刻。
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
            self.was_visible = false;
            return None;
        }
        let visible_now = availability == TrayAvailability::Available && close_to_tray;
        if self.login_pending {
            if ui_claimed {
                self.login_pending = false;
                self.deadline = None;
                self.was_visible = visible_now;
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
                    self.was_visible = false;
                    return None;
                }
            }
            return Some(self.finish_login(LoginAction::LaunchMinimized));
        }

        // 运行期宿主短暂缺失：只暂停空闲退出，不补开窗口、不重新置登录意图。
        if visible_now {
            self.deadline = None;
            self.was_visible = true;
            return None;
        }
        let host_waiting = watching
            && availability == TrayAvailability::Unavailable(TrayUnavailableReason::NoHost)
            && close_to_tray;
        if host_waiting {
            if let Some(deadline) = self.deadline {
                if now < deadline {
                    self.was_visible = false;
                    return None;
                }
                self.deadline = None;
            } else if self.was_visible {
                self.deadline = Some(now + TRAY_GRACE);
                self.was_visible = false;
                return None;
            }
        }
        self.deadline = None;
        self.was_visible = false;
        None
    }

    fn finish_login(&mut self, action: LoginAction) -> LoginAction {
        self.login_pending = false;
        self.deadline = None;
        self.was_visible = action == LoginAction::StayInTray;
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
            ("600ms", Some(Duration::from_millis(600))),
            ("4s", Some(Duration::from_secs(4))),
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
            startup.advance(
                start + Duration::from_secs(1),
                true,
                NO_HOST,
                true,
                true,
                false
            ),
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
            startup.advance(
                start + Duration::from_secs(1),
                true,
                NO_HOST,
                true,
                false,
                true
            ),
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
        for second in 1..5 {
            assert_eq!(
                startup.advance(
                    start + Duration::from_secs(second),
                    true,
                    NO_HOST,
                    true,
                    false,
                    false
                ),
                None
            );
            assert_eq!(startup.deadline(), Some(deadline));
        }
    }

    #[test]
    fn runtime_loss_pauses_idle_for_one_grace_without_relaunching_or_closing() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        // 登录完成：托盘可见。
        assert_eq!(
            startup.advance(start, true, AVAILABLE, true, false, false),
            Some(LoginAction::StayInTray)
        );
        let lost = start + Duration::from_secs(10);
        assert_eq!(
            startup.advance(lost, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), Some(lost + TRAY_GRACE));
        // 新宿主在宽限内恢复：清期限，不补开窗。
        assert_eq!(
            startup.advance(
                lost + Duration::from_secs(2),
                true,
                AVAILABLE,
                true,
                false,
                false
            ),
            None
        );
        assert_eq!(startup.deadline(), None);
        // 再次丢失只有新一轮宽限；长时间缺失到期后回到既有非驻留规则。
        let lost_again = lost + Duration::from_secs(20);
        assert_eq!(
            startup.advance(lost_again, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), Some(lost_again + TRAY_GRACE));
        assert_eq!(
            startup.advance(lost_again + TRAY_GRACE, true, NO_HOST, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(
                lost_again + TRAY_GRACE + Duration::from_secs(30),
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
                lost_again + TRAY_GRACE + Duration::from_secs(60),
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
            startup.advance(
                start + Duration::from_secs(1),
                true,
                NO_HOST,
                false,
                false,
                false
            ),
            Some(LoginAction::LaunchMinimized)
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(
                start + Duration::from_secs(1),
                true,
                NO_HOST,
                true,
                false,
                false
            ),
            None
        );
    }

    #[test]
    fn preference_or_init_failure_clears_recovery_grace() {
        let start = Instant::now();
        let mut startup = TrayStartup::new(true);
        assert_eq!(
            startup.advance(start, true, AVAILABLE, true, false, false),
            Some(LoginAction::StayInTray)
        );
        let lost = start + Duration::from_secs(1);
        assert_eq!(
            startup.advance(lost, true, NO_HOST, true, false, false),
            None
        );
        assert!(startup.deadline().is_some());
        assert_eq!(
            startup.advance(
                lost + Duration::from_secs(1),
                true,
                NO_HOST,
                false,
                false,
                false
            ),
            None
        );
        assert_eq!(startup.deadline(), None);

        assert_eq!(
            startup.advance(start, true, AVAILABLE, true, false, false),
            None
        );
        assert_eq!(
            startup.advance(lost, true, INIT_FAILED, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), None);
        assert_eq!(
            startup.advance(lost, true, NO_DISPLAY, true, false, false),
            None
        );
        assert_eq!(startup.deadline(), None);
    }
}
