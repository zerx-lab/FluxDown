//! 变更记录：展开后的逐条记录、撤销，以及推进「N 分钟前」的定时刷新。

use std::time::Duration;

use fluxdown_protocol::{SyncHistoryEntryDto, SyncHistoryRevertParams, method};
use fluxdown_ui_components::{ButtonVariant, button};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, ParentElement, Styled, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{h_flex, v_flex};

use super::{SyncScopeView, pill};
use crate::link::now_unix_ms;
use crate::sync_scope::{
    BadgeTone, history_change_key, key_label, relative_time, relative_time_changes_in,
};
use crate::{t, t_with, ui};

/// 相对时间复查的最长间隔：新到的记录从「刚刚」起算，不能等到下一个远期跨档点才刷新。
const HISTORY_TICK_MAX: Duration = Duration::from_secs(60);

/// 相对时间复查的最短间隔，防止跨档点贴着现在时空转。
const HISTORY_TICK_MIN: Duration = Duration::from_secs(1);

/// 距最近一次记录相对时间跨档的时长（限制在复查区间内）；没有记录为 `None`。
fn next_tick(history: &[SyncHistoryEntryDto], now_unix_ms: i64) -> Option<Duration> {
    history
        .iter()
        .map(|entry| relative_time_changes_in(now_unix_ms, entry.at_unix_ms))
        .min()
        .map(|delay| delay.clamp(HISTORY_TICK_MIN, HISTORY_TICK_MAX))
}

impl SyncScopeView {
    pub(super) fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_open = !self.history_open;
        if self.history_open {
            self.reload(cx);
        } else {
            self.history.clear();
            cx.notify();
        }
    }

    pub(super) fn revert(&mut self, id: &str, cx: &mut Context<Self>) {
        let params =
            serde_json::to_value(SyncHistoryRevertParams { id: id.to_owned() }).unwrap_or_default();
        self.run(method::AGENT_SYNC_REVERT, params, cx);
    }

    /// 记录里的「N 分钟前」由时钟推进，不在任何被追踪的状态里：retained 渲染只在依赖变化时
    /// 重建本视图，必须在相对时间跨档时主动 notify。每次载入记录重新起一轮，旧一轮在下次醒来时
    /// 因代次不符退出；记录收起、视图释放同样结束循环。
    pub(super) fn start_history_ticker(&mut self, cx: &mut Context<Self>) {
        self.history_tick += 1;
        let ticket = self.history_tick;
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(delay) = this.update(cx, |this, _| {
                    if this.history_tick != ticket || !this.history_open {
                        return None;
                    }
                    next_tick(&this.history, now_unix_ms())
                }) else {
                    // 账户视图或窗口已释放，结束定时刷新。
                    return;
                };
                let Some(delay) = delay else {
                    return;
                };
                cx.background_executor().timer(delay).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.history_tick == ticket && this.history_open {
                        cx.notify();
                    }
                }) else {
                    return;
                };
            }
        })
        .detach();
    }

    pub(super) fn history_section(
        &self,
        translator: &Translator,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let now = now_unix_ms();
        let rows: Vec<AnyElement> = self
            .history
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let (key, count) = relative_time(now, entry.at_unix_ms);
                let time = t_with(translator, key, &[("n", &count.to_string())]);
                let caption = match &entry.device_name {
                    Some(device) => format!("{device} · {time}"),
                    None => time.to_string(),
                };
                let title = key_label(translator, &entry.key, &entry.label);
                let id = entry.id.clone();
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .py(tokens.spacing.xxs)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(tokens.typography.sm.size)
                                    .line_height(tokens.typography.sm.line_height)
                                    .text_color(tokens.colors.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(tokens.typography.xs.size)
                                    .line_height(tokens.typography.xs.line_height)
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(caption),
                            ),
                    )
                    .child(pill(
                        t(translator, history_change_key(&entry.change)),
                        BadgeTone::Neutral,
                        cx,
                    ))
                    .when(entry.revertible, |row| {
                        row.child(
                            button(
                                ("sync-history-revert", index),
                                t(translator, "syncHistoryRevert"),
                                ButtonVariant::Secondary,
                                cx,
                            )
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.revert(&id, cx);
                                },
                            )),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap(tokens.spacing.xs)
            .child(ui::group_heading(t(translator, "syncHistory"), None, cx))
            .when(rows.is_empty(), |column| {
                column.child(
                    div()
                        .text_size(tokens.typography.xs.size)
                        .line_height(tokens.typography.xs.line_height)
                        .text_color(extended.colors.text_tertiary)
                        .child(t(translator, "syncHistoryEmpty")),
                )
            })
            .children(rows)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at_unix_ms: i64) -> SyncHistoryEntryDto {
        SyncHistoryEntryDto {
            id: "h".to_owned(),
            key: "bt.enable_dht".to_owned(),
            label: "bt.enable_dht".to_owned(),
            change: "changed".to_owned(),
            device_name: None,
            at_unix_ms,
            revertible: false,
        }
    }

    #[test]
    fn no_entries_need_no_ticking() {
        assert_eq!(next_tick(&[], 1_000_000), None);
    }

    #[test]
    fn tick_follows_the_nearest_label_change_within_bounds() {
        let now = 10_000_000_000;
        // 刚刚（0 秒前）：下一次跨档在 60 秒后。
        assert_eq!(next_tick(&[entry(now)], now), Some(HISTORY_TICK_MAX));
        // 59.5 秒前：半秒后跨档，但不低于最短间隔。
        assert_eq!(
            next_tick(&[entry(now - 59_500)], now),
            Some(HISTORY_TICK_MIN)
        );
        // 几天前的记录离跨档很远，仍按最长间隔复查（新记录随时会到）。
        assert_eq!(
            next_tick(&[entry(now - 3 * 86_400_000)], now),
            Some(HISTORY_TICK_MAX)
        );
        // 多条取最近的一个。
        assert_eq!(
            next_tick(&[entry(now - 3 * 86_400_000), entry(now - 59_500)], now),
            Some(HISTORY_TICK_MIN)
        );
    }
}
