//! 诊断与日志：环境自检报告与就地修复；日志导出、级别与大小上限。
//! 检查项 `id`/`hint`/`repair.action` 由 agent 给出。

use fluxdown_protocol::{ApplicationErrorCode, DiagnosticLevel, ErrorReason, RpcErrorData, method};
use fluxdown_ui_components::{
    ButtonVariant, DialogIntent, FluxIcon, Reveal, button, dialog_title, level_transition,
    loading_button,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, ClipboardItem, FontWeight, IntoElement as _, ParentElement, SharedString,
    Styled, Window, div,
};
use gpui_component::{WindowExt as _, h_flex, v_flex};
use serde_json::{Value, json};

use super::{SectionContext, camel};
use crate::store::SettingsStore;
use crate::ui::{
    Control, NavGroup, SettingsPage, SettingsRow, SettingsSection, body_text, meta_text,
    row_loading_button,
};

const LOG_LEVEL_PREF: &str = "diagnostics.log_level";
pub(crate) const PAGE: &str = "doctor";

mod download;
pub(crate) use download::summary;

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    ctx.page(PAGE, NavGroup::System, "Doctor", FluxIcon::ClipboardList)
        .sections([
            SettingsSection::new()
                .title(ctx.t("diagPcHost"))
                .row(download::panel(ctx)),
            SettingsSection::new()
                .title(ctx.t("diagPcOther"))
                .subtitle(ctx.t("doctorDesc"))
                .row(diagnostics_row(ctx)),
            logs_section(ctx, cx),
        ])
}

/// 检测工具栏；报告生成后在下方展开。
fn diagnostics_row(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let run = ctx.t("doctorRun");
    let running = ctx.t("doctorRunning");
    let copy = ctx.t("doctorCopyReport");
    let never = ctx.t("doctorNeverRun");
    let toolbar = toolbar(store, translator, run, running, copy, never);
    let report_store = ctx.store();
    let report_translator = ctx.translator.clone();
    let mut row = SettingsRow::custom(move |disabled, key, window: &mut Window, cx: &mut App| {
        let toolbar = toolbar(disabled, key, window, cx);
        let has_report = report_store.read(cx).diagnostics().is_some();
        let progress = level_transition(
            SharedString::from(format!("{key}-report")),
            if has_report { 1. } else { 0. },
            window,
            cx,
        );
        let report = (has_report && progress > 0.).then(|| {
            report_list(&report_store, &report_translator, disabled, cx).opacity(progress)
        });
        v_flex().w_full().child(toolbar).child(Reveal::new(
            SharedString::from(format!("{key}-report-reveal")),
            progress,
            div().w_full().children(report),
        ))
    })
    .keywords([ctx.t("doctorRun"), ctx.t("doctorCopyReport")]);
    row.title = ctx.t("doctorTitle");
    row
}

fn toolbar(
    store: gpui::Entity<SettingsStore>,
    translator: fluxdown_ui_i18n::Translator,
    run: SharedString,
    running: SharedString,
    copy: SharedString,
    never: SharedString,
) -> impl Fn(bool, &SharedString, &mut Window, &mut App) -> gpui::Div + 'static {
    move |disabled, key, window: &mut Window, cx: &mut App| {
        let busy = store.read(cx).is_busy("diagnostics");
        // 修复动作同样占用 `diagnostics`，只有「运行检测」本身才让该按钮转圈。
        let running_check = store.read(cx).is_busy_untagged("diagnostics");
        let report = store.read(cx).diagnostics().cloned();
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
        let copy_report = report.clone();
        let copy_translator = translator.clone();
        let outcome_level = level_transition(
            SharedString::from(format!("{key}-outcome")),
            if outcome.is_some() { 1. } else { 0. },
            window,
            cx,
        );
        let tokens = active_theme(cx).tokens();
        let extended = active_theme(cx).extended().colors;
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
                            .opacity(outcome_level)
                            .text_color(if ok {
                                extended.success
                            } else {
                                tokens.colors.destructive
                            })
                            .child(SharedString::from(text))
                    })),
            )
            .child(
                h_flex()
                    .gap(tokens.spacing.sm)
                    .child(
                        button("doctor-copy", copy.clone(), ButtonVariant::Secondary, cx)
                            .disabled(disabled || copy_report.is_none())
                            .on_click(move |_, _, cx| {
                                if let Some(report) = &copy_report {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        render_report(report, &copy_translator),
                                    ));
                                }
                            }),
                    )
                    .child(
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
    }
}

/// 环境检查会写临时测试文件、修复会改系统设置：执行前必须确认。`action` 为 `None` = 整体检查。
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

fn report_list(
    store: &gpui::Entity<SettingsStore>,
    translator: &fluxdown_ui_i18n::Translator,
    disabled: bool,
    cx: &App,
) -> gpui::Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended().colors;
    let mut column = v_flex()
        .w_full()
        .pt(tokens.spacing.sm)
        .gap(tokens.spacing.xs);
    let Some(report) = store.read(cx).diagnostics().cloned() else {
        return column;
    };
    let busy = store.read(cx).is_busy("diagnostics");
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
    column
}

fn logs_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let size = ctx
        .daemon_number("log_max_size_mb")
        .unit(fluxdown_ui_components::size_units::labels()[2]);
    let mut section = ctx.section("Logs").row(
        ctx.setting("LogExportButton", export_control(ctx))
            .description(ctx.t("logExportDesc")),
    );
    if ctx.store.read(cx).pref(LOG_LEVEL_PREF).is_some() {
        let options = [
            ("auto", "diagnosticsLogLevelAuto"),
            ("debug", "diagnosticsLogLevelDebug"),
            ("info", "diagnosticsLogLevelInfo"),
            ("warn", "diagnosticsLogLevelWarn"),
            ("error", "diagnosticsLogLevelError"),
        ]
        .into_iter()
        .map(|(value, label)| (SharedString::from(value), ctx.t(label)))
        .collect();
        section = section.row(ctx.setting(
            "DiagnosticsLogLevel",
            ctx.pref_dropdown(LOG_LEVEL_PREF, "auto", options),
        ));
    }
    section.row(ctx.setting("LogMaxSize", size))
}

fn export_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let export = ctx.t("setExport");
    let open = ctx.t("setOpenFolder");
    Control::custom(move |disabled, _key, _window, cx: &mut App| -> AnyElement {
        let tokens = active_theme(cx).tokens();
        let busy = store.read(cx).is_busy("logExport");
        let opening = store.read(cx).is_busy_tagged("logExport", "openLogDir");
        let exporting = store.read(cx).is_busy_tagged("logExport", "exportLogs");
        let export_store = store.clone();
        let open_store = store.clone();
        h_flex()
            .gap(tokens.spacing.sm)
            .child(
                loading_button(
                    "doctor-open-log-dir",
                    open.clone(),
                    ButtonVariant::Secondary,
                    opening,
                    cx,
                )
                .disabled(disabled || opening)
                .on_click(move |_, _, cx| {
                    open_store.update(cx, |store, cx| {
                        store.call_with(
                            "logExport",
                            method::AGENT_DIAGNOSTICS_LOG_PATHS,
                            json!({}),
                            cx,
                            |store, result, cx| {
                                if let Ok(value) = result
                                    && let Some(dir) = value
                                        .get("agentLogDir")
                                        .and_then(serde_json::Value::as_str)
                                        .filter(|dir| !dir.is_empty())
                                {
                                    store.call_simple(
                                        "logExport",
                                        method::AGENT_PLATFORM_OPEN_PATH,
                                        json!({ "path": dir, "reveal": false }),
                                        None,
                                        cx,
                                    );
                                    store.tag_busy("logExport", "openLogDir");
                                }
                            },
                        );
                        store.tag_busy("logExport", "openLogDir");
                    });
                }),
            )
            .child(
                loading_button(
                    "doctor-export-logs",
                    export.clone(),
                    ButtonVariant::Primary,
                    exporting,
                    cx,
                )
                .disabled(disabled || busy)
                .on_click(move |_, _, cx| {
                    let store = export_store.clone();
                    let receiver =
                        cx.prompt_for_new_path(&std::env::temp_dir(), Some("fluxdown-logs.zip"));
                    cx.spawn(async move |cx| {
                        if let Ok(Ok(Some(path))) = receiver.await {
                            let target = path.display().to_string();
                            store.update(cx, |store, cx| {
                                store.call_simple(
                                    "logExport",
                                    method::AGENT_DIAGNOSTICS_EXPORT_LOGS,
                                    json!({ "targetPath": target }),
                                    Some("logExportSuccessNotice"),
                                    cx,
                                );
                                store.tag_busy("logExport", "exportLogs");
                            });
                        }
                    })
                    .detach();
                }),
            )
            .into_any_element()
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

/// 纯文本报告（供复制到反馈）。
fn render_report(
    report: &fluxdown_protocol::DiagnosticsReportDto,
    translator: &fluxdown_ui_i18n::Translator,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "FluxDown {} · {} · {}\nagent data dir: {}\ndaemon connected: {}\n\n",
        report.app_version,
        report.platform,
        report.generated_at_unix_ms,
        report.agent_data_dir,
        report.daemon_connected
    ));
    for check in &report.checks {
        let level = match check.level {
            DiagnosticLevel::Ok => "OK",
            DiagnosticLevel::Warn => "WARN",
            DiagnosticLevel::Error => "ERROR",
            DiagnosticLevel::Info => "INFO",
        };
        let label_key = format!("doctorCheck{}", camel(&check.id));
        let label = translator.text(&label_key);
        out.push_str(&format!("[{level}] {label}"));
        if !check.target.is_empty() {
            out.push_str(&format!(" ({})", check.target));
        }
        out.push_str(&format!(": {}\n", check.detail));
        if !check.hint.is_empty() {
            out.push_str(&format!("  hint: {}\n", check.hint));
        }
    }
    out
}
