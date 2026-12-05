//! 同步页的三个对话框：重新同步的取向（以哪一份为准）、覆盖 / 恢复的变更清单确认、
//! 待处理凭据的补填表单。结果都交回 [`SyncScopeView`]（重拉范围树、显示错误）。

use std::rc::Rc;

use fluxdown_protocol::{
    SyncAcceptPendingParams, SyncBulkPlanDto, SyncPendingDto, SyncPrefer, method,
};
use fluxdown_ui_components::{
    ControlExt as _, FillExtra, FillField, FillSpec, FillSubmit, card, dialog_scroll_body,
    dialog_title, field_hint, open_fill_dialog,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, ClickEvent, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::sync_scope::{
    URL_FIELD, URL_NO_CREDENTIALS_ACTION, URL_NO_CREDENTIALS_LABEL_KEY, bulk_action_key,
    bulk_action_tone, fill_field_secret, offers_url_no_credentials,
};
use crate::sync_view::{BulkKind, SyncScopeView, pill};

/// 对话框底部按钮行：右对齐。
fn footer() -> gpui::Div {
    h_flex().w_full().justify_end().gap(px(8.))
}

// ───────────────────────── 取向 ─────────────────────────

/// 把本机专属项重新加入同步：云端可能已有不同的值，让用户选以哪一份为准。
pub(crate) fn open_prefer(
    view: &Entity<SyncScopeView>,
    keys: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = view.read(cx).text("syncPreferTitle", cx);
    let desc = view.read(cx).text("syncPreferDesc", cx);
    let cancel = view.read(cx).text("cancel", cx);
    let cloud = view.read(cx).text("syncPreferCloud", cx);
    let local = view.read(cx).text("syncPreferLocal", cx);
    let view = view.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (view, keys) = (view.clone(), keys.clone());
        let (desc, cancel, cloud, local) =
            (desc.clone(), cancel.clone(), cloud.clone(), local.clone());
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, cx| {
                let spacing = active_theme(cx).tokens().spacing;
                let choose = |prefer: SyncPrefer| {
                    let (view, keys) = (view.clone(), keys.clone());
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        window.close_dialog(cx);
                        let keys = keys.clone();
                        view.update(cx, |this, cx| this.set_scope(keys, true, prefer, cx));
                    }
                };
                content.child(
                    v_flex()
                        .w_full()
                        .gap(spacing.lg)
                        .child(field_hint(desc.clone(), cx))
                        .child(
                            footer()
                                .child(
                                    Button::new("sync-prefer-cancel")
                                        .outline()
                                        .label(cancel.clone())
                                        .control(cx)
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("sync-prefer-cloud")
                                        .outline()
                                        .label(cloud.clone())
                                        .control(cx)
                                        .on_click(choose(SyncPrefer::Cloud)),
                                )
                                .child(
                                    Button::new("sync-prefer-local")
                                        .primary()
                                        .label(local.clone())
                                        .control(cx)
                                        .on_click(choose(SyncPrefer::Local)),
                                ),
                        ),
                )
            })
    });
}

// ───────────────────────── 同时同步凭据 ─────────────────────────

/// 打开「同时同步凭据」前的风险确认：确认才写回策略，取消保持关闭。
pub(crate) fn open_credentials_confirm(
    view: &Entity<SyncScopeView>,
    collection: String,
    window: &mut Window,
    cx: &mut App,
) {
    let title = view.read(cx).text("syncCredentialsConfirmTitle", cx);
    let body = view.read(cx).text("syncCredentialsConfirmBody", cx);
    let cancel = view.read(cx).text("cancel", cx);
    let action = view.read(cx).text("syncCredentialsConfirmAction", cx);
    let view = view.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (view, collection) = (view.clone(), collection.clone());
        let (body, cancel, action) = (body.clone(), cancel.clone(), action.clone());
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(440.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, cx| {
                let spacing = active_theme(cx).tokens().spacing;
                let (view, collection) = (view.clone(), collection.clone());
                content.child(
                    v_flex()
                        .w_full()
                        .gap(spacing.lg)
                        .child(field_hint(body.clone(), cx))
                        .child(
                            footer()
                                .child(
                                    Button::new("sync-credentials-cancel")
                                        .outline()
                                        .label(cancel.clone())
                                        .control(cx)
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("sync-credentials-confirm")
                                        .primary()
                                        .label(action.clone())
                                        .control(cx)
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            let collection = collection.clone();
                                            view.update(cx, |this, cx| {
                                                this.set_policy(
                                                    &collection,
                                                    true,
                                                    |policy, value| policy.sync_credentials = value,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        ),
                )
            })
    });
}

// ───────────────────────── 覆盖 / 恢复清单 ─────────────────────────

/// 清单一行：显示名、动作文案与动作码（决定胶囊语气）。
type PlanRow = (SharedString, SharedString, String);

/// 清单对话框的静态文案。
#[derive(Clone)]
struct PlanTexts {
    subtitle: SharedString,
    empty: SharedString,
    cancel: SharedString,
    close: SharedString,
    apply: SharedString,
}

/// 清单列表：每行显示名 + 动作胶囊，行间发丝线分隔。
fn plan_list(rows: &[PlanRow], cx: &App) -> gpui::Div {
    let tokens = active_theme(cx).tokens().clone();
    let extended = active_theme(cx).extended().clone();
    card(cx)
        .w_full()
        .flex()
        .flex_col()
        .children(
            rows.iter()
                .enumerate()
                .map(|(index, (label, action, tone))| {
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(tokens.spacing.md)
                        .px(tokens.spacing.md)
                        .py(tokens.spacing.sm)
                        .when(index > 0, |row| {
                            row.border_t(extended.stroke.thin)
                                .border_color(extended.colors.hairline)
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(tokens.typography.sm.size)
                                .line_height(tokens.typography.sm.line_height)
                                .text_color(tokens.colors.foreground)
                                .child(label.clone()),
                        )
                        .child(pill(action.clone(), bulk_action_tone(tone), cx))
                }),
        )
}

/// 清单底部按钮：有变更时「取消 / 确认」，没有变更只留「关闭」。
fn plan_footer(
    view: Entity<SyncScopeView>,
    kind: BulkKind,
    has_changes: bool,
    texts: &PlanTexts,
    cx: &App,
) -> gpui::Div {
    footer()
        .child(
            Button::new("sync-bulk-cancel")
                .outline()
                .label(if has_changes {
                    texts.cancel.clone()
                } else {
                    texts.close.clone()
                })
                .control(cx)
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
        .when(has_changes, |row| {
            row.child(
                Button::new("sync-bulk-apply")
                    .primary()
                    .label(texts.apply.clone())
                    .control(cx)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        view.update(cx, |this, cx| {
                            this.apply_bulk(kind, cx);
                        });
                    }),
            )
        })
}

/// 覆盖云端 / 恢复本机的 `dryRun` 清单：逐项列出将做的动作，确认后才执行。
pub(crate) fn open_bulk_plan(
    view: &Entity<SyncScopeView>,
    kind: BulkKind,
    plan: SyncBulkPlanDto,
    window: &mut Window,
    cx: &mut App,
) {
    let title = view.read(cx).text("syncBulkConfirmTitle", cx);
    let texts = PlanTexts {
        subtitle: view.read(cx).text(kind.title_key(), cx),
        empty: view.read(cx).text("syncBulkEmpty", cx),
        cancel: view.read(cx).text("cancel", cx),
        close: view.read(cx).text("close", cx),
        apply: view.read(cx).text("syncBulkConfirm", cx),
    };
    let rows: Vec<PlanRow> = plan
        .changes
        .iter()
        .map(|change| {
            (
                SharedString::from(view.read(cx).key_label(&change.key, &change.label, cx)),
                view.read(cx).text(bulk_action_key(&change.action), cx),
                change.action.clone(),
            )
        })
        .collect();
    let view = view.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (view, texts, rows) = (view.clone(), texts.clone(), rows.clone());
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(480.))
            .on_ok(|_, _, _| false)
            .content(move |content, _, cx| {
                let tokens = active_theme(cx).tokens().clone();
                let has_changes = !rows.is_empty();
                content.min_h_0().child(
                    v_flex()
                        .w_full()
                        .min_h_0()
                        .gap(tokens.spacing.lg)
                        .child(
                            div()
                                .text_size(tokens.typography.sm.size)
                                .line_height(tokens.typography.sm.line_height)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.colors.foreground)
                                .child(texts.subtitle.clone()),
                        )
                        .child(if has_changes {
                            dialog_scroll_body(
                                "sync-bulk-plan-scroll",
                                Some(px(360.)),
                                plan_list(&rows, cx),
                                cx,
                            )
                            .into_any_element()
                        } else {
                            field_hint(texts.empty.clone(), cx).into_any_element()
                        })
                        .child(plan_footer(view.clone(), kind, has_changes, &texts, cx)),
                )
            })
    });
}

// ───────────────────────── 凭据补填 ─────────────────────────

/// 补填新成员缺失的凭据字段（订阅 Cookie / 地址 token、Webhook 地址 / 密钥）；
/// 提交后由 agent 用补全的值创建成员。字段不会上云。
pub(crate) fn open_fill(
    view: &Entity<SyncScopeView>,
    pending: SyncPendingDto,
    window: &mut Window,
    cx: &mut App,
) {
    let text = |key: &str| view.read(cx).text(key, cx);
    let hint = view.read(cx).key_label(&pending.key, &pending.label, cx);
    let fields = pending
        .missing_fields
        .iter()
        .map(|name| FillField {
            name: name.clone(),
            label: view.read(cx).field_label(&pending.key, name, cx),
            secret: fill_field_secret(name),
            value: String::new(),
        })
        .collect();
    // 订阅凭据待补填项：多提供一个「地址不含凭据」提交（同样带上补填的值）。
    let extra = offers_url_no_credentials(&pending).then(|| FillExtra {
        label: text(URL_NO_CREDENTIALS_LABEL_KEY),
        action: URL_NO_CREDENTIALS_ACTION,
        requires: URL_FIELD.to_owned(),
    });
    let spec = FillSpec {
        title: text("syncPendingCredentials"),
        hint: SharedString::from(hint),
        fields,
        cancel: text("cancel"),
        confirm: text("confirm"),
        extra,
        submit: accept_pending_submit(view.clone(), pending.id),
    };
    open_fill_dialog(spec, window, cx);
}

/// 提交即 `agent.sync.acceptPending`：成功后重拉同步页，失败把本地化错误文案交给对话框。
fn accept_pending_submit(view: Entity<SyncScopeView>, id: String) -> FillSubmit {
    Rc::new(move |values, action, cx| {
        let values: serde_json::Map<String, serde_json::Value> = values
            .into_iter()
            .map(|(name, value)| (name, serde_json::Value::String(value)))
            .collect();
        let params = serde_json::to_value(SyncAcceptPendingParams {
            id: id.clone(),
            values,
            action: action.map(str::to_owned),
        })
        .unwrap_or_default();
        let future = view
            .read(cx)
            .execute(method::AGENT_SYNC_ACCEPT_PENDING, params, cx);
        let view = view.clone();
        let mut async_cx = cx.to_async();
        Box::pin(async move {
            match future.await {
                Ok(_) => {
                    view.update(&mut async_cx, |view, cx| view.reload(cx));
                    Ok(())
                }
                Err(error) => {
                    Err(view.read_with(&async_cx, |view, cx| view.error_text(&error, cx)))
                }
            }
        })
    })
}
