//! 社区加速：本月贡献、加速资格与「帮助其他用户」开关（Web `CommunityCard.tsx`）。
//!
//! 加速由 FluxCloud 按账号权益决定，这里没有开关。打开页面、重连、手动刷新与月初重新统计时读取，不轮询。

use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, CommunityAccountDto, CommunityLimitsParams, CommunityMonthDto,
    CommunityStateDto, RpcErrorData, method,
};
use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, DialogIntent, FluxIcon, card, dialog_footer, dialog_title,
    loading_button, size_units, tabular_numbers, toast,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, App, ClickEvent, Context, Div, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Task, Window, div,
};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::Button,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};

use super::cloud_features::row_icon;
use crate::billing::format_local_date;
use crate::community::{
    Access, DAILY_CHOICES, Line, PRIVACY_URL, SPEED_CHOICES, acceleration_line, duration_line,
    limit_choices, reset_wait, sharing_status,
};
use crate::errors::{ErrorContext, error_text};
use crate::host::{AccountHost, AccountHostEvent};
use crate::link::now_unix_ms;
use crate::{AccountCommand, t, t_with, ui};

pub(crate) struct CommunityView {
    host: Entity<AccountHost>,
    /// `state` 所属的账号；换账号即清空，不显示前一个账号的数据。
    user_id: Option<String>,
    state: Option<CommunityStateDto>,
    failed: bool,
    busy: bool,
    /// 只采用最后一次请求的结果。
    latest: u64,
    /// 到重新统计的时刻再读一次；替换即取消上一个。
    reset_timer: Option<Task<()>>,
    /// 到了重置时刻之后已经试过几次。
    reset_tries: u32,
}

impl CommunityView {
    pub(crate) fn new(host: Entity<AccountHost>, cx: &mut Context<Self>) -> Self {
        cx.observe(&host, |this, _, cx| {
            this.follow_account(cx);
            cx.notify();
        })
        .detach();
        cx.subscribe(&host, |this, _, event, cx| {
            if matches!(event, AccountHostEvent::SnapshotReplaced) && this.user_id.is_some() {
                this.load(method::AGENT_COMMUNITY_GET, cx);
            }
        })
        .detach();
        let mut this = Self {
            host,
            user_id: None,
            state: None,
            failed: false,
            busy: false,
            latest: 0,
            reset_timer: None,
            reset_tries: 0,
        };
        this.follow_account(cx);
        this
    }

    /// 宿主支持且已登录时才显示。
    pub(crate) fn visible(&self) -> bool {
        self.user_id.is_some()
    }

    fn follow_account(&mut self, cx: &mut Context<Self>) {
        let host = self.host.read(cx);
        let user_id = host
            .controller
            .session()
            .filter(|_| host.community_supported())
            .map(|session| session.user.id.clone());
        if self.user_id == user_id {
            return;
        }
        self.user_id = user_id;
        self.state = None;
        self.failed = false;
        self.busy = false;
        self.latest += 1;
        self.reset_timer = None;
        self.reset_tries = 0;
        if self.user_id.is_some() {
            self.load(method::AGENT_COMMUNITY_GET, cx);
        }
    }

    fn load(&mut self, method: &'static str, cx: &mut Context<Self>) {
        let request = self.request(method, serde_json::json!({}), cx);
        cx.spawn(async move |this, cx| {
            let (ticket, result) = request.await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.settle(ticket, result, cx).is_some() {
                    log::debug!("community state request failed");
                }
            }) else {
                // 账户页已释放。
                return;
            };
        })
        .detach();
    }

    fn set_sharing(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.change(
            method::AGENT_COMMUNITY_SET_SHARING,
            serde_json::json!({ "enabled": enabled }),
            window,
            cx,
        );
    }

    fn set_limit(&mut self, limit: Limit, bytes: u64, window: &mut Window, cx: &mut Context<Self>) {
        let mut params = CommunityLimitsParams::default();
        match limit {
            Limit::Speed => params.upload_limit_bytes = Some(bytes),
            Limit::Daily => params.daily_upload_bytes = Some(bytes),
        }
        self.change(
            method::AGENT_COMMUNITY_SET_LIMITS,
            serde_json::json!(params),
            window,
            cx,
        );
    }

    /// 改一项设置；失败时提示。
    fn change(
        &mut self,
        method: &'static str,
        params: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self.request(method, params, cx);
        cx.spawn_in(window, async move |this, cx| {
            let (ticket, result) = request.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if let Some(error) = this.settle(ticket, result, cx) {
                    let translator = this.host.read(cx).translator().read(cx);
                    let message = error_text(translator, &error, ErrorContext::General);
                    window.push_notification(toast::error(message), cx);
                }
            }) else {
                // 账户页或窗口已释放。
                return;
            };
        })
        .detach();
    }

    fn request(
        &mut self,
        method: &'static str,
        params: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = (u64, Result<CommunityStateDto, RpcErrorData>)> + 'static {
        self.latest += 1;
        self.busy = true;
        cx.notify();
        let ticket = self.latest;
        let future = self
            .host
            .read(cx)
            .port()
            .execute(AccountCommand::Community { method, params });
        async move {
            let result = future.await.and_then(|value| {
                serde_json::from_value(value).map_err(|error| {
                    log::warn!("community state is malformed: {error:#}");
                    RpcErrorData::new(ApplicationErrorCode::Internal, false)
                })
            });
            (ticket, result)
        }
    }

    /// 采用结果；被后来的请求取代时忽略。失败时保留上次的数值并交出错误。
    fn settle(
        &mut self,
        ticket: u64,
        result: Result<CommunityStateDto, RpcErrorData>,
        cx: &mut Context<Self>,
    ) -> Option<RpcErrorData> {
        if ticket != self.latest {
            return None;
        }
        self.busy = false;
        cx.notify();
        match result {
            Ok(state) => {
                self.failed = false;
                self.state = Some(state);
                self.schedule_reset(cx);
                None
            }
            Err(error) => {
                self.failed = true;
                self.schedule_reset(cx);
                Some(error)
            }
        }
    }

    fn schedule_reset(&mut self, cx: &mut Context<Self>) {
        let next = self
            .state
            .as_ref()
            .and_then(|state| state.account.as_ref())
            .and_then(|account| chrono::DateTime::parse_from_rfc3339(&account.month.resets_at).ok())
            .and_then(|at| reset_wait(at.timestamp_millis(), now_unix_ms(), self.reset_tries));
        self.reset_timer = next.map(|(wait, tries)| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let Ok(()) = this.update(cx, |this, cx| {
                    this.reset_tries = tries;
                    this.load(method::AGENT_COMMUNITY_REFRESH, cx);
                }) else {
                    // 账户页已释放。
                    return;
                };
            })
        });
    }
}

/// 开启前说明会公开哪些信息、占用什么；确认后才提交。
///
/// 在本 view 的事件回调里调用，此时 entity 正被更新，再 `read` 它会 panic，所以只收 `host`。
fn confirm_sharing(
    host: &Entity<AccountHost>,
    view: Entity<CommunityView>,
    window: &mut Window,
    cx: &mut App,
) {
    let translator = host.read(cx).translator().read(cx);
    let title = t(translator, "communityConsentTitle");
    let description = t(translator, "communityConsentDesc");
    let ok = t(translator, "communityConsentOk");
    let cancel = t(translator, "cancel");
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let view = view.clone();
        alert
            .title(dialog_title(title.clone(), cx))
            .description(description.clone())
            .footer(dialog_footer(
                Some(cancel.clone()),
                ok.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                view.update(cx, |view, cx| view.set_sharing(true, window, cx));
                true
            })
    });
}

fn size(bytes: u64) -> String {
    size_units::format_bytes(bytes, 5)
}

fn line_text(translator: &Translator, line: Line) -> SharedString {
    let (key, hours, minutes) = duration_line(line.minutes);
    let time = translator.text_with(
        key,
        &[("h", &hours.to_string()), ("m", &minutes.to_string())],
    );
    let date = line
        .at
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
        .map(|at| format_local_date(&at.to_rfc3339()))
        .unwrap_or_default();
    let count = line.count.to_string();
    t_with(
        translator,
        line.key,
        &[("time", &time), ("date", &date), ("n", &count)],
    )
}

fn small(text: SharedString, color: Hsla, cx: &App) -> Div {
    let xs = &active_theme(cx).tokens().typography.xs;
    div()
        .text_size(xs.size)
        .line_height(xs.line_height)
        .text_color(color)
        .child(text)
}

fn heading(text: SharedString, cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    div()
        .text_size(tokens.typography.sm.size)
        .line_height(tokens.typography.sm.line_height)
        .font_weight(FontWeight::MEDIUM)
        .text_color(tokens.colors.foreground)
        .child(text)
}

fn stat(value: SharedString, label: SharedString, cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(tokens.spacing.xxs)
        .child(
            div()
                .text_size(tokens.typography.lg.size)
                .line_height(tokens.typography.lg.line_height)
                .font_weight(FontWeight::SEMIBOLD)
                .font_features(tabular_numbers())
                .text_color(tokens.colors.foreground)
                .truncate()
                .child(value),
        )
        .child(small(label, tokens.colors.muted_foreground, cx))
}

fn month_stats(translator: &Translator, month: &CommunityMonthDto, cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    let times = t_with(
        translator,
        "communityHelpedTimes",
        &[("n", &month.times_helped.to_string())],
    );
    v_flex()
        .gap(tokens.spacing.sm)
        .child(
            h_flex()
                .w_full()
                .gap(tokens.spacing.md)
                .child(stat(
                    size(month.uploaded_bytes).into(),
                    t(translator, "communityGiven"),
                    cx,
                ))
                .child(stat(
                    size(month.downloaded_bytes).into(),
                    t(translator, "communityReceived"),
                    cx,
                ))
                .child(stat(times, t(translator, "communityHelped"), cx)),
        )
        .child(small(
            t_with(
                translator,
                "communityResets",
                &[
                    ("date", &format_local_date(&month.resets_at)),
                    ("size", &size(month.previous_uploaded_bytes)),
                ],
            ),
            tokens.colors.muted_foreground,
            cx,
        ))
}

fn row(cx: &App) -> Div {
    let spacing = &active_theme(cx).tokens().spacing;
    h_flex()
        .w_full()
        .items_center()
        .gap(spacing.md)
        .px(spacing.md)
        .py(spacing.sm)
}

fn acceleration_row(
    translator: &Translator,
    account: &CommunityAccountDto,
    disabled: bool,
    cx: &mut Context<CommunityView>,
) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens().clone();
    let (warning, success) = (
        theme.extended().colors.warning,
        theme.extended().colors.success,
    );
    let muted = tokens.colors.muted_foreground;
    let primary = tokens.colors.primary;
    let (access, line) = acceleration_line(account);
    let message = account
        .blocked
        .as_ref()
        .and_then(|blocked| blocked.message.clone())
        .filter(|message| !message.is_empty());
    row(cx)
        .child(row_icon(&tokens, FluxIcon::Zap, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(tokens.spacing.xxs)
                .child(heading(t(translator, "communityAccelTitle"), cx))
                .child(small(line_text(translator, line), muted, cx))
                .children(message.map(|message| small(message.into(), warning, cx)))
                .child(small(t(translator, "communityPrivacy"), muted, cx))
                .child(
                    h_flex().child(
                        small(t(translator, "communityPrivacyLink"), primary, cx)
                            .id("community-privacy")
                            .cursor_pointer()
                            .hover(|style| style.underline())
                            .on_click(|_, _, cx| cx.open_url(PRIVACY_URL)),
                    ),
                )
                .children((!disabled).then(|| {
                    h_flex().child(
                        small(t(translator, "communityReportLink"), primary, cx)
                            .id("community-report")
                            .cursor_pointer()
                            .hover(|style| style.underline())
                            .on_click(cx.listener(|view, _, window, cx| {
                                crate::dialogs::community_report::open(&view.host, window, cx);
                            })),
                    )
                })),
        )
        .child(
            small(
                t(translator, access.key()),
                if access == Access::On { success } else { muted },
                cx,
            )
            .flex_none(),
        )
}

fn sharing_row(
    translator: &Translator,
    state: &CommunityStateDto,
    disabled: bool,
    cx: &mut Context<CommunityView>,
) -> Div {
    let tokens = active_theme(cx).tokens().clone();
    let blocked = state
        .account
        .as_ref()
        .is_some_and(|account| account.blocked.is_some());
    let row = row(cx);
    #[cfg(test)]
    let row = row.debug_selector(|| "community-sharing-row".into());
    row.child(row_icon(&tokens, FluxIcon::CloudUpload, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(tokens.spacing.xxs)
                .child(heading(t(translator, "communityShareTitle"), cx))
                .child(small(
                    t(translator, "communityShareDesc"),
                    tokens.colors.muted_foreground,
                    cx,
                )),
        )
        .child(
            Switch::new("community-sharing")
                .checked(state.sharing)
                // 账号受限时不能开启，但随时可以关闭。
                .disabled(disabled || (blocked && !state.sharing))
                .on_click(cx.listener(|view, checked: &bool, window, cx| {
                    if *checked {
                        confirm_sharing(&view.host, cx.entity(), window, cx);
                    } else {
                        view.set_sharing(false, window, cx);
                    }
                })),
        )
}

#[derive(Clone, Copy)]
enum Limit {
    Speed,
    Daily,
}

/// 一项上传限制：标题与下拉。
fn limit_picker(
    translator: &Translator,
    limit: Limit,
    current: u64,
    disabled: bool,
    cx: &mut Context<CommunityView>,
) -> Div {
    let tokens = active_theme(cx).tokens().clone();
    let (id, title, choices) = match limit {
        Limit::Speed => (
            "community-speed-limit",
            "communitySpeedLimit",
            &SPEED_CHOICES[..],
        ),
        Limit::Daily => (
            "community-daily-limit",
            "communityDailyLimit",
            &DAILY_CHOICES[..],
        ),
    };
    let label = |bytes: u64| -> SharedString {
        match (limit, bytes) {
            (_, 0) => t(translator, "communityUnlimited"),
            (Limit::Speed, _) => format!("{}/s", size(bytes)).into(),
            (Limit::Daily, _) => size(bytes).into(),
        }
    };
    let options: Vec<_> = limit_choices(choices, current)
        .into_iter()
        .map(|bytes| (bytes, label(bytes)))
        .collect();
    let view = cx.weak_entity();
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(tokens.spacing.xs)
        .child(small(
            t(translator, title),
            tokens.colors.muted_foreground,
            cx,
        ))
        .child(
            Button::new(id)
                .outline()
                .control(cx)
                .label(label(current))
                .disabled(disabled)
                .dropdown_caret(true)
                .w_full()
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    options.iter().fold(menu, |menu, (bytes, label)| {
                        let (view, bytes) = (view.clone(), *bytes);
                        menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(bytes == current)
                                .on_click(move |_, window, cx| {
                                    let Ok(()) = view.update(cx, |view, cx| {
                                        view.set_limit(limit, bytes, window, cx);
                                    }) else {
                                        // 账户页已释放。
                                        return;
                                    };
                                }),
                        )
                    })
                }),
        )
}

impl Render for CommunityView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let host = self.host.read(cx);
        let stale = host.controller.is_stale();
        let disabled = stale || self.busy;
        let translator = host.translator().read(cx).clone();
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let muted = tokens.colors.muted_foreground;
        let (success, warning) = (
            theme.extended().colors.success,
            theme.extended().colors.warning,
        );
        let status = self.state.as_ref().and_then(sharing_status);
        let account = self.state.as_ref().and_then(|state| state.account.as_ref());

        let summary = match account {
            Some(account) => {
                let stale = self.failed || self.state.as_ref().is_some_and(|state| state.stale);
                month_stats(&translator, &account.month, cx).children(stale.then(|| {
                    let time = chrono::DateTime::from_timestamp_millis(account.updated_at_unix_ms)
                        .map(|at| {
                            at.with_timezone(&chrono::Local)
                                .format("%Y-%m-%d %H:%M")
                                .to_string()
                        })
                        .unwrap_or_default();
                    small(
                        t_with(&translator, "communityStale", &[("time", &time)]),
                        warning,
                        cx,
                    )
                }))
            }
            None => {
                let key = if self.failed {
                    "communityLoadFailed"
                } else {
                    "communityLoading"
                };
                small(t(&translator, key), muted, cx)
            }
        };

        let mut body = card(cx)
            .w_full()
            .flex()
            .flex_col()
            .child(div().w_full().p(tokens.spacing.md).child(summary));
        if let Some(account) = account {
            body = body.child(ui::row_divider(cx)).child(acceleration_row(
                &translator,
                account,
                stale,
                cx,
            ));
        }
        if let Some(state) = &self.state {
            body = body
                .child(ui::row_divider(cx))
                .child(sharing_row(&translator, state, disabled, cx))
                .child(ui::row_divider(cx))
                .child(
                    row(cx)
                        .child(limit_picker(
                            &translator,
                            Limit::Speed,
                            state.upload_limit_bytes,
                            disabled,
                            cx,
                        ))
                        .child(limit_picker(
                            &translator,
                            Limit::Daily,
                            state.daily_upload_bytes,
                            disabled,
                            cx,
                        )),
                );
        }

        v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .child(ui::group_heading(
                        t(&translator, "communityTitle"),
                        Some(t(&translator, "communityDesc")),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap(tokens.spacing.sm)
                            .children(status.map(|(active, key)| {
                                small(
                                    t(&translator, key),
                                    if active { success } else { muted },
                                    cx,
                                )
                            }))
                            .child(
                                loading_button(
                                    "community-refresh",
                                    t(&translator, "communityRefresh"),
                                    ButtonVariant::Secondary,
                                    self.busy,
                                    cx,
                                )
                                .disabled(disabled)
                                .on_click(cx.listener(
                                    |view, _: &ClickEvent, _, cx| {
                                        view.load(method::AGENT_COMMUNITY_REFRESH, cx);
                                    },
                                )),
                            ),
                    ),
            )
            .child(body)
    }
}

#[cfg(all(test, debug_assertions))]
#[allow(clippy::expect_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use fluxdown_protocol::{
        AgentSnapshot, ApplicationErrorCode, CommunityStateDto, RpcErrorData, method,
    };
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, px};
    use gpui_component::{Root, WindowExt as _};

    use super::CommunityView;
    use crate::{AccountCommand, AccountPort, PortFuture, host::AccountHost};

    /// 记下每次开关请求，并按请求的值应答。
    #[derive(Default)]
    struct SharingPort(Mutex<Vec<bool>>);

    impl SharingPort {
        fn requests(&self) -> Vec<bool> {
            self.0.lock().expect("requests").clone()
        }
    }

    impl AccountPort for SharingPort {
        fn execute(&self, command: AccountCommand) -> PortFuture<serde_json::Value> {
            let AccountCommand::Community { method, params } = command else {
                return Box::pin(async {
                    Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, false))
                });
            };
            assert_eq!(method, method::AGENT_COMMUNITY_SET_SHARING);
            let sharing = params
                .get("enabled")
                .and_then(serde_json::Value::as_bool)
                .expect("enabled");
            self.0.lock().expect("requests").push(sharing);
            Box::pin(async move {
                Ok(serde_json::json!(CommunityStateDto {
                    signed_in: true,
                    sharing,
                    ..Default::default()
                }))
            })
        }

        fn fetch_avatar(&self, _: String) -> PortFuture<Vec<u8>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn click_switch(cx: &mut VisualTestContext) {
        cx.refresh().expect("draw");
        cx.run_until_parked();
        let row = cx
            .debug_bounds("community-sharing-row")
            .expect("sharing row");
        // 开关贴着行的右侧内边距。
        let mut at = row.center();
        at.x = row.right() - px(24.);
        cx.simulate_click(at, Modifiers::default());
        cx.run_until_parked();
    }

    fn dialog_open(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    #[gpui::test]
    fn sharing_switch_asks_before_turning_on_and_turns_off_directly(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
        });
        let translator = I18nCatalog::load_embedded().expect("i18n").translator("en");
        let port = Arc::new(SharingPort::default());
        let (_, cx) = cx.add_window_view(|window, cx| {
            let translator = cx.new(|_| translator);
            let host = cx.new(|cx| {
                let mut host = AccountHost::new(translator, port.clone(), cx);
                host.controller.replace_snapshot(&AgentSnapshot::default());
                host
            });
            let view = cx.new(|cx| {
                let mut view = CommunityView::new(host, cx);
                view.state = Some(CommunityStateDto {
                    signed_in: true,
                    ..Default::default()
                });
                view
            });
            Root::new(view, window, cx)
        });

        click_switch(cx);
        assert!(dialog_open(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!dialog_open(cx));
        assert!(port.requests().is_empty());

        click_switch(cx);
        assert!(dialog_open(cx));
        assert!(port.requests().is_empty());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!dialog_open(cx));
        assert_eq!(port.requests(), [true]);

        click_switch(cx);
        assert!(!dialog_open(cx));
        assert_eq!(port.requests(), [true, false]);
    }
}
