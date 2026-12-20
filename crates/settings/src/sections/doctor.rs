//! Doctor：环境自检报告与就地修复。检查项 `id`/`hint`/`repair.action` 由 agent 给出。

use fluxdown_protocol::{ApplicationErrorCode, DiagnosticLevel, ErrorReason, RpcErrorData};
use fluxdown_ui_components::{ButtonVariant, DialogIntent, FluxIcon, dialog_title, loading_button};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{App, FontWeight, IntoElement as _, ParentElement, SharedString, Styled, Window, div};
use gpui_component::{WindowExt as _, h_flex, v_flex};
use serde_json::Value;

use super::{SectionContext, camel};
use crate::ui::{
    SettingsPage, SettingsRow, SettingsSection, body_text, meta_text, row_loading_button,
};

mod download;
pub(crate) use download::summary;

pub(crate) fn page(ctx: &SectionContext, _cx: &mut App) -> SettingsPage {
    SettingsPage::new(
        "doctor",
        ctx.t("downloadDiagTitle"),
        ctx.t("diagPcDesc"),
        FluxIcon::Gauge,
    )
    .sections([
        SettingsSection::new()
            .title(ctx.t("diagPcHost"))
            .row(download::panel(ctx)),
        SettingsSection::new()
            .title(ctx.t("diagPcOther"))
            .subtitle(ctx.t("doctorDesc"))
            .row(toolbar_item(ctx))
            .row(report_item(ctx)),
    ])
}

fn toolbar_item(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let run = ctx.t("doctorRun");
    let running = ctx.t("doctorRunning");
    let never = ctx.t("doctorNeverRun");
    SettingsRow::custom(move |disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        let extended = active_theme(cx).extended().colors;
        let busy = store.read(cx).is_busy("diagnostics");
        // 修复动作同样占用 `diagnostics`，只有「运行检测」本身才让该按钮转圈。
        let running_check = store.read(cx).is_busy_untagged("diagnostics");
        let report = store.read(cx).diagnostics();
        let outcome = store
            .read(cx)
            .transient(crate::store::DOCTOR_REPAIR_OUTCOME)
            .and_then(|outcome| {
                let key = outcome.get("key").and_then(Value::as_str)?;
                let ok = outcome.get("ok").and_then(Value::as_bool).unwrap_or(false);
                Some((translator.text(key).to_owned(), ok))
            });
        let summary = report.as_ref().map_or_else(
            || never.to_string(),
            |report| {
                let issues = report
                    .checks
                    .iter()
                    .filter(|check| {
                        matches!(check.level, DiagnosticLevel::Warn | DiagnosticLevel::Error)
                    })
                    .count();
                if issues == 0 {
                    translator.text("doctorAllHealthy").to_owned()
                } else {
                    translator.text_with("doctorIssuesFound", &[("n", &issues.to_string())])
                }
            },
        );
        let run_store = store.clone();
        let confirm_translator = translator.clone();
        let session = store.read(cx).download_diag.session;
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(tokens.spacing.md)
            .child(
                v_flex()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        body_text(cx)
                            .text_color(tokens.colors.muted_foreground)
                            .child(SharedString::from(summary)),
                    )
                    .children(outcome.map(|(text, ok)| {
                        meta_text(cx)
                            .text_color(if ok {
                                extended.success
                            } else {
                                tokens.colors.destructive
                            })
                            .child(SharedString::from(text))
                    })),
            )
            .child(
                h_flex().gap(tokens.spacing.sm).child(
                    loading_button(
                        "doctor-run",
                        if running_check {
                            running.clone()
                        } else {
                            run.clone()
                        },
                        ButtonVariant::Primary,
                        running_check,
                        cx,
                    )
                    .disabled(disabled || busy)
                    .on_click(move |_, window, cx| {
                        let store = run_store.clone();
                        confirm_environment(&confirm_translator, None, window, cx, move |cx| {
                            store.update(cx, |store, cx| {
                                if store.download_diag.session != session
                                    || store.is_busy("diagnostics")
                                {
                                    return;
                                }
                                store.clear_repair_outcome(cx);
                                store.run_diagnostics(cx);
                            });
                        });
                    }),
                ),
            )
            .into_any_element()
    })
    .keywords([
        ctx.t("doctorRun"),
        ctx.t("doctorTitle"),
        ctx.t("settingsCatDoctor"),
    ])
}

fn report_item(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    SettingsRow::custom(move |disabled, _key, _window, cx: &mut App| {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let extended = theme.extended().colors;
        let Some(report) = store.read(cx).diagnostics() else {
            return div().into_any_element();
        };
        let busy = store.read(cx).is_busy("diagnostics");
        let mut column = v_flex().w_full().gap(tokens.spacing.xs);
        for (index, check) in report.checks.iter().enumerate() {
            let label_key = format!("doctorCheck{}", camel(&check.id));
            let mut title = translator.text(&label_key).to_owned();
            if !check.target.is_empty() {
                title.push_str(" · ");
                title.push_str(&check.target);
            }
            let level_key = match check.level {
                DiagnosticLevel::Ok => "doctorLevelOk",
                DiagnosticLevel::Warn => "doctorLevelWarn",
                DiagnosticLevel::Error => "doctorLevelError",
                DiagnosticLevel::Info => "doctorLevelInfo",
            };
            let level_color = match check.level {
                DiagnosticLevel::Ok => extended.success,
                DiagnosticLevel::Warn => extended.warning,
                DiagnosticLevel::Error => tokens.colors.destructive,
                DiagnosticLevel::Info => tokens.colors.muted_foreground,
            };
            let hint = (!check.hint.is_empty()).then(|| {
                translator
                    .text(&format!("doctorHint{}", camel(&check.hint)))
                    .to_owned()
            });
            let mut row = h_flex()
                .w_full()
                .items_start()
                .gap(tokens.spacing.sm)
                .px(tokens.spacing.sm)
                .py(tokens.spacing.xs)
                .rounded(tokens.radius.md)
                .border_1()
                .border_color(extended.hairline)
                .child(
                    meta_text(cx)
                        .flex_none()
                        .w(theme.text_extent(64.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(level_color)
                        .child(SharedString::from(translator.text(level_key).to_owned())),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(tokens.spacing.xxs)
                        .child(body_text(cx).child(SharedString::from(title)))
                        .child(meta_text(cx).child(SharedString::from(check.detail.clone())))
                        .children(hint.map(|hint| {
                            meta_text(cx)
                                .text_color(tokens.colors.foreground)
                                .child(SharedString::from(hint))
                        })),
                );
            if let Some(repair) = &check.repair {
                let action_key = format!("doctorAction{}", camel(&repair.action));
                let label = SharedString::from(translator.text(&action_key).to_owned());
                let repair_store = store.clone();
                let confirm_translator = translator.clone();
                let confirm_label = if repair.target.is_empty() {
                    label.clone()
                } else {
                    SharedString::from(format!("{label} · {}", repair.target))
                };
                let session = store.read(cx).download_diag.session;
                let params = repair.clone();
                // 同名队列 / RSS 源 / 分类会产生相同的 id·target，按行序区分按钮与忙碌标签。
                let tag = SharedString::from(format!("{index}-{}-{}", check.id, check.target));
                let repairing = store.read(cx).is_busy_tagged("diagnostics", &tag);
                row = row.child(
                    row_loading_button(
                        SharedString::from(format!("doctor-repair-{tag}")),
                        label,
                        ButtonVariant::Secondary,
                        repairing,
                        cx,
                    )
                    .disabled(disabled || busy)
                    .on_click(move |_, window, cx| {
                        let params = params.clone();
                        let tag = tag.clone();
                        let store = repair_store.clone();
                        confirm_environment(
                            &confirm_translator,
                            Some(confirm_label.clone()),
                            window,
                            cx,
                            move |cx| {
                                store.update(cx, |store, cx| {
                                    if store.download_diag.session != session
                                        || store.is_busy("diagnostics")
                                    {
                                        return;
                                    }
                                    store.repair_diagnostics(params.clone(), cx);
                                    store.tag_busy("diagnostics", tag.clone());
                                });
                            },
                        );
                    }),
                );
            }
            column = column.child(row);
        }
        column.into_any_element()
    })
}

/// 修复结果的就地提示（i18n 键）与成功标记：授权被取消、无法授权、修复后仍未通过等按
/// [`ErrorReason`] 给出可操作的说明，其余错误回退按错误码的通用文案。
pub(crate) fn repair_outcome(
    action: &str,
    result: &Result<Value, RpcErrorData>,
) -> (&'static str, bool) {
    match result {
        Ok(_) => (
            match action {
                "test_notification" => "doctorTestNotificationSent",
                "open_settings" => "doctorSettingsOpened",
                "fix_comspec" => "doctorComspecFixed",
                _ => "doctorRepairSucceeded",
            },
            true,
        ),
        Err(error) => (
            match error.reason {
                Some(ErrorReason::ElevationCancelled) => "doctorRepairCancelled",
                Some(ErrorReason::ElevationUnavailable) => "doctorRepairUnavailable",
                Some(ErrorReason::RunningElevated) => "doctorRepairRunningElevated",
                Some(ErrorReason::RepairIncomplete) => "doctorRepairIncomplete",
                Some(ErrorReason::RepairNotApplicable) => "doctorRepairNotApplicable",
                _ if error.code == ApplicationErrorCode::Cancelled => "doctorRepairCancelled",
                _ => crate::store::SettingsErrorKind::from_rpc(error).i18n_key(),
            },
            false,
        ),
    }
}

fn confirm_environment(
    translator: &Translator,
    action: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
    confirmed: impl Fn(&mut App) + 'static,
) {
    let description = translator
        .text(if action.is_some() {
            "diagPcRepair"
        } else {
            "diagPcLegacy"
        })
        .to_owned();
    let title = action.unwrap_or_else(|| translator.text("doctorRun").to_owned().into());
    let cancel = SharedString::from(translator.text("cancel").to_owned());
    let confirm = SharedString::from(translator.text("confirm").to_owned());
    let confirmed = std::rc::Rc::new(confirmed);
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let confirmed = confirmed.clone();
        alert
            .title(dialog_title(title.clone(), cx))
            .description(description.clone())
            .footer(fluxdown_ui_components::dialog_footer(
                Some(cancel.clone()),
                confirm.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, _, cx| {
                confirmed(cx);
                true
            })
    });
}
