//! 待处理项：标题行 + 展开后的逐项卡片与操作。

use fluxdown_protocol::{
    SyncAcceptPendingParams, SyncPendingDto, SyncPendingIdParams, SyncPendingKind, method,
};
use fluxdown_ui_components::{ButtonVariant, FluxIcon, button, field_hint};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{Icon, h_flex, v_flex};

use super::{SyncScopeView, chevron, pill, row_title};
use crate::dialogs::sync as sync_dialogs;
use crate::sync_scope::{BadgeTone, PendingAction, key_label, pending_actions, pending_kind_key};
use crate::{t, t_with};

/// 批量删除成员名单最多列出的个数；其余以省略号收尾。
const MEMBER_PREVIEW: usize = 8;

fn pending_tone(kind: SyncPendingKind) -> BadgeTone {
    match kind {
        SyncPendingKind::Incoming => BadgeTone::Info,
        SyncPendingKind::BulkDelete => BadgeTone::Danger,
        SyncPendingKind::Credentials | SyncPendingKind::Consent | SyncPendingKind::NeedsPlugin => {
            BadgeTone::Warning
        }
    }
}

fn action_variant(action: PendingAction) -> ButtonVariant {
    match action {
        PendingAction::Fill | PendingAction::Accept | PendingAction::BulkRestore => {
            ButtonVariant::Primary
        }
        PendingAction::Dismiss | PendingAction::BulkKeep => ButtonVariant::Secondary,
        PendingAction::BulkFollow => ButtonVariant::Destructive,
    }
}

/// 成员名单预览：最多 [`MEMBER_PREVIEW`] 个，超出以省略号收尾；没有成员为 `None`。
fn members_preview(members: &[String]) -> Option<String> {
    if members.is_empty() {
        return None;
    }
    let mut text = members
        .iter()
        .take(MEMBER_PREVIEW)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if members.len() > MEMBER_PREVIEW {
        text.push_str(" …");
    }
    Some(text)
}

impl SyncScopeView {
    pub(super) fn toggle_pending(&mut self, cx: &mut Context<Self>) {
        self.pending_open = !self.pending_open;
        cx.notify();
    }

    fn pending_action(
        &mut self,
        pending: &SyncPendingDto,
        action: PendingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PendingAction::Fill => {
                let (view, pending) = (cx.entity(), pending.clone());
                window.defer(cx, move |window, cx| {
                    sync_dialogs::open_fill(&view, pending, window, cx);
                });
            }
            PendingAction::Dismiss => {
                let params = serde_json::to_value(SyncPendingIdParams {
                    id: pending.id.clone(),
                })
                .unwrap_or_default();
                self.run(method::AGENT_SYNC_DISMISS_PENDING, params, cx);
            }
            PendingAction::Accept
            | PendingAction::BulkFollow
            | PendingAction::BulkKeep
            | PendingAction::BulkRestore => {
                let params = serde_json::to_value(SyncAcceptPendingParams {
                    id: pending.id.clone(),
                    values: serde_json::Map::new(),
                    action: action.bulk_action().map(str::to_owned),
                })
                .unwrap_or_default();
                self.run(method::AGENT_SYNC_ACCEPT_PENDING, params, cx);
            }
        }
    }

    pub(super) fn pending_section(
        &self,
        translator: &Translator,
        count: u32,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let open = self.pending_open;
        let header = h_flex()
            .id("sync-pending-toggle")
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .px(tokens.spacing.md)
            .py(tokens.spacing.sm)
            .rounded(tokens.radius.md)
            .bg(tokens.colors.muted)
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_pending(cx)))
            .child(
                Icon::new(FluxIcon::CircleAlert)
                    .size(extended.icon.md)
                    .text_color(extended.colors.warning),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(tokens.typography.sm.size)
                    .line_height(tokens.typography.sm.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.colors.foreground)
                    .child(t(translator, "syncPendingTitle")),
            )
            .child(pill(count.to_string(), BadgeTone::Warning, cx))
            .child(chevron(open, cx));
        let rows: Vec<AnyElement> = if open {
            self.pending
                .iter()
                .enumerate()
                .map(|(index, item)| self.pending_row(index, item, translator, disabled, cx))
                .collect()
        } else {
            Vec::new()
        };
        v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .child(header)
            .children(rows)
            .into_any_element()
    }

    fn pending_row(
        &self,
        index: usize,
        item: &SyncPendingDto,
        translator: &Translator,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let title = key_label(translator, &item.key, &item.label);
        let members = members_preview(&item.members);
        let buttons: Vec<AnyElement> = pending_actions(item.kind)
            .iter()
            .enumerate()
            .map(|(slot, action)| {
                let action = *action;
                let pending = item.clone();
                button(
                    ("sync-pending-action", index * 8 + slot),
                    t(translator, action.label_key()),
                    action_variant(action),
                    cx,
                )
                .disabled(disabled)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pending_action(&pending, action, window, cx);
                }))
                .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap(tokens.spacing.xs)
            .px(tokens.spacing.md)
            .py(tokens.spacing.sm)
            .rounded(tokens.radius.md)
            .border(extended.stroke.thin)
            .border_color(extended.colors.hairline)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .child(row_title(title, cx).font_weight(FontWeight::MEDIUM))
                    .child(pill(
                        t(translator, pending_kind_key(item.kind)),
                        pending_tone(item.kind),
                        cx,
                    )),
            )
            .when_some(item.source_device.clone(), |column, device| {
                column.child(field_hint(
                    t_with(
                        translator,
                        "syncPendingFrom",
                        &[("device", device.as_str())],
                    ),
                    cx,
                ))
            })
            .when_some(members, |column, members| {
                column.child(
                    div()
                        .text_size(tokens.typography.xs.size)
                        .line_height(tokens.typography.xs.line_height)
                        .text_color(tokens.colors.muted_foreground)
                        .child(members),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_end()
                    .gap(tokens.spacing.sm)
                    .children(buttons),
            )
            .into_any_element()
    }
}
