use fluxdown_protocol::download_diagnostics::{Finding, Report};
use fluxdown_ui_components::{ButtonVariant, button, loading_button, tooltip_view};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, ClipboardItem, Div, Entity, FontWeight, InteractiveElement as _,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Window,
};
use gpui_component::{
    Disableable as _,
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

use crate::DownloadDiagnosticsAction;
use crate::sections::{SectionContext, subscription::format_unix};
use crate::store::{SettingsStore, download_diagnostics::TaskLabel};
use crate::ui::{SettingsRow, body_text, meta_text};

fn known_key(code: &str, tr: &Translator) -> Option<String> {
    if code.is_empty()
        || code.len() > 48
        || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let key = format!("downloadDiag_{code}");
    (tr.text(&key) != key).then_some(key)
}

/// Never copy the incoming summary, identifiers, evidence values or localized free text.
pub(crate) fn summary(report: &Report, tr: &Translator) -> String {
    let mut text = String::new();
    for finding in report
        .findings
        .iter()
        .filter(|f| known_key(&f.code, tr).is_some())
        .take(64)
    {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&finding.code);
    }
    text
}

fn title(name: &str, fallback: &str) -> String {
    let name = name.trim();
    if name.is_empty()
        || name.contains("://")
        || name.to_ascii_lowercase().starts_with("magnet:")
        || name.contains(['?', '#'])
        || name.chars().any(char::is_control)
    {
        fallback.to_owned()
    } else {
        name.to_owned()
    }
}

fn task_label(task: &TaskLabel, tr: &Translator) -> String {
    let status = match task.status {
        0 => "statusPending",
        1 => "statusDownloading",
        2 => "statusPaused",
        3 => "statusCompleted",
        4 => "statusError",
        5 => "statusPreparing",
        _ => "downloadDiagUnknown",
    };
    let time = task
        .created
        .parse::<i64>()
        .map(format_unix)
        .unwrap_or_default();
    format!(
        "{} · {} · {time}",
        title(&task.name, tr.text("diagPcTask")),
        tr.text(status)
    )
}

fn ellipsis(id: impl Into<gpui::ElementId>, text: String, cx: &App) -> impl gpui::IntoElement {
    let label = SharedString::from(text);
    body_text(cx)
        .id(id)
        .min_w_0()
        .flex_1()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .child(label.clone())
        .tooltip(move |window, cx| tooltip_view(label.clone(), window, cx))
}

struct Search {
    input: Entity<InputState>,
    _subscription: Subscription,
}

fn task_picker(
    store: &Entity<SettingsStore>,
    tr: &Translator,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let session = store.read(cx).download_diag.session;
    let search = window.use_keyed_state(
        SharedString::from(format!("diag-task-search-{session}")),
        cx,
        {
            let store = store.clone();
            let placeholder = tr.text("diagPcSearch").to_owned();
            move |window, cx| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                let _subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |_: &mut Search, input, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            let query = input.read(cx).value().trim().to_lowercase();
                            store.update(cx, |store, cx| {
                                if store.download_diag.session == session {
                                    store.download_diag.query = query;
                                    cx.notify();
                                }
                            });
                        }
                    },
                );
                Search {
                    input,
                    _subscription,
                }
            }
        },
    );
    let d = &store.read(cx).download_diag;
    let gap = active_theme(cx).tokens().spacing.sm;
    let mut list = v_flex()
        .w_full()
        .min_w_0()
        .gap(gap)
        .child(Input::new(&search.read(cx).input));
    let mut found = false;
    for (index, task) in d.choices.iter().enumerate() {
        let label = task_label(task, tr);
        if !d.query.is_empty() && !label.to_lowercase().contains(&d.query) {
            continue;
        }
        found = true;
        let id = task.id.clone();
        let store = store.clone();
        list = list.child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(gap)
                .child(ellipsis(("diag-task-name", index), label, cx))
                .child(
                    button(
                        ("diag-select", index),
                        tr.text("diagPcSelect").to_owned(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .disabled(d.listing)
                    .on_click(move |_, _, cx| {
                        store.update(cx, |store, cx| {
                            if store.download_diag.session == session {
                                store.open_download_diagnostics(Some(id.clone()), cx);
                            }
                        })
                    }),
                ),
        );
    }
    if !found && !d.listing {
        list = list.child(meta_text(cx).child(tr.text("diagPcNoMatch").to_owned()));
    }
    let first = store.clone();
    let next = store.clone();
    list.child(
        h_flex()
            .flex_wrap()
            .gap(gap)
            .child(
                button(
                    "diag-first",
                    tr.text("diagPcFirst").to_owned(),
                    ButtonVariant::Secondary,
                    cx,
                )
                .disabled(d.listing)
                .on_click(move |_, _, cx| {
                    first.update(cx, |store, cx| store.list_diagnostic_tasks(false, cx))
                }),
            )
            .child(
                loading_button(
                    "diag-next",
                    tr.text("diagPcNext").to_owned(),
                    ButtonVariant::Secondary,
                    d.listing,
                    cx,
                )
                .disabled(d.listing || d.next.is_none())
                .on_click(move |_, _, cx| {
                    next.update(cx, |store, cx| store.list_diagnostic_tasks(true, cx))
                }),
            ),
    )
}

fn settings_target(code: &str) -> crate::SettingsTarget {
    let (page, tab) = match code {
        "http407" | "proxyNone" | "proxyAuto" | "proxySystem" | "proxyManual" | "proxyUnknown"
        | "routeProxy" | "routeRuleProxy" | "routeRuleDirect" | "btTrackerProxy" => ("proxy", ""),
        _ => ("download", "connection"),
    };
    crate::SettingsTarget {
        page,
        tab,
        row: None,
    }
}

fn finding_row(
    f: &Finding,
    index: usize,
    store: &Entity<SettingsStore>,
    tr: &Translator,
    cx: &App,
) -> Div {
    let d = &store.read(cx).download_diag;
    let generation = d.generation;
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended().colors;
    let key = known_key(&f.code, tr);
    let (level, color) = match (key.is_some(), f.level.as_str()) {
        (true, "error") => ("doctorLevelError", tokens.colors.destructive),
        (true, "warning") => ("doctorLevelWarn", extended.warning),
        (true, "ok") => ("doctorLevelOk", extended.success),
        (true, "info") => ("doctorLevelInfo", tokens.colors.muted_foreground),
        _ => ("downloadDiagUnknown", tokens.colors.muted_foreground),
    };
    let label = key.as_ref().map_or_else(
        || tr.text("downloadDiagUnknown").to_owned(),
        |key| {
            let value = f.value.map_or_else(|| "—".to_owned(), |v| v.to_string());
            tr.text_with(key, &[("value", &value)])
        },
    );
    let mut row = v_flex()
        .w_full()
        .min_w_0()
        .gap(tokens.spacing.xxs)
        .child(
            meta_text(cx)
                .text_color(color)
                .child(tr.text(level).to_owned()),
        )
        .child(
            body_text(cx)
                .font_weight(if index == 0 {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .child(label),
        );
    if d.show_details && key.is_some() {
        let layer = match f.layer.as_str() {
            "device" => "diagPcDevice",
            "network" => "diagPcNetwork",
            "policy" => "diagPcPolicy",
            "task" => "diagPcTask",
            "protocol" => "diagPcProtocol",
            _ => "downloadDiagUnknown",
        };
        row = row.child(meta_text(cx).child(format!("{} · {}", tr.text(layer), f.code)));
    }
    let target = settings_target(&f.code);
    let action = match f.action.as_deref() {
        Some("queue") => Some(("queue", "diagPcQueue")),
        Some("retry") if d.task_id.is_some() => Some(("retry", "diagPcRetry")),
        Some("selection") if d.task_id.is_some() => Some(("selection", "diagPcSelection")),
        Some("settings") => Some((
            "settings",
            if target.page == "proxy" {
                "settingsCatProxy"
            } else {
                "diagPcSettings"
            },
        )),
        Some("environment") => Some(("environment", "diagPcOther")),
        _ => None,
    };
    if let Some((action, label)) = action
        && key.is_some()
    {
        let store = store.clone();
        let tr = tr.clone();
        row = row.child(
            h_flex().child(
                button(
                    ("diag-action", index),
                    tr.text(label).to_owned(),
                    ButtonVariant::Link,
                    cx,
                )
                .disabled(d.busy || d.plan.is_some())
                .on_click(move |_, window, cx| {
                    if store.read(cx).download_diag.generation != generation {
                        return;
                    }
                    if action == "environment" {
                        let store = store.clone();
                        super::confirm_environment(&tr, None, window, cx, move |cx| {
                            store.update(cx, |store, cx| {
                                if store.download_diag.generation == generation
                                    && !store.is_busy("diagnostics")
                                {
                                    store.clear_repair_outcome(cx);
                                    store.run_diagnostics(cx);
                                }
                            });
                        });
                    } else {
                        if action == "settings" {
                            store.update(cx, |_, cx| cx.emit(target.clone()));
                            return;
                        }
                        store.update(cx, |store, cx| {
                            cx.emit(DownloadDiagnosticsAction {
                                task_id: store.download_diag.task_id.clone().unwrap_or_default(),
                                action: action.to_owned(),
                            })
                        });
                    }
                }),
            ),
        );
    }
    row
}

fn probes(store: &Entity<SettingsStore>, tr: &Translator, report: &Report, cx: &App) -> Div {
    let d = &store.read(cx).download_diag;
    let generation = d.generation;
    let gap = active_theme(cx).tokens().spacing.sm;
    let mut panel = v_flex().w_full().min_w_0().gap(gap);
    for (check, key) in [
        ("directory", "diagPcDirectory"),
        ("current", "diagPcCurrent"),
        ("direct", "diagPcDirect"),
    ] {
        if !report.checks.iter().any(|item| item == check) {
            continue;
        }
        let selected = d.checks.iter().any(|item| item == check);
        let store = store.clone();
        panel = panel.child(
            Checkbox::new(SharedString::from(format!("diag-check-{check}")))
                .label(tr.text(key).to_owned())
                .checked(selected)
                .disabled(d.busy || d.plan.is_some())
                .on_click(move |checked, _, cx| {
                    store.update(cx, |store, cx| {
                        let d = &mut store.download_diag;
                        if d.generation != generation || d.busy || d.plan.is_some() {
                            return;
                        }
                        // Writes and direct connections each require their own confirmation.
                        d.checks.clear();
                        if *checked {
                            d.checks.push(check.to_owned());
                        }
                        cx.notify();
                    })
                }),
        );
    }
    if let Some(plan) = &d.plan {
        let run = store.clone();
        let cancel = store.clone();
        let impact = match plan.checks.first().map(String::as_str) {
            Some("directory") => "diagPcWriteImpact",
            Some("direct") => "diagPcDirectImpact",
            _ => "diagPcCurrentImpact",
        };
        return panel
            .child(h_flex().min_w_0().w_full().child(ellipsis(
                "diag-target",
                plan.target.clone(),
                cx,
            )))
            .child(body_text(cx).child(tr.text(impact).to_owned()))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(gap)
                    .child(
                        loading_button(
                            "diag-run",
                            tr.text("diagPcRun").to_owned(),
                            ButtonVariant::Primary,
                            d.running,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            run.update(cx, |store, cx| store.run_probe(generation, cx))
                        }),
                    )
                    .child(
                        button(
                            "diag-cancel",
                            tr.text("cancel").to_owned(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, |store, cx| store.cancel_probe(cx))
                        }),
                    ),
            );
    }
    let plan = store.clone();
    panel.child(
        h_flex().child(
            button(
                "diag-plan",
                tr.text("downloadDiagDeep").to_owned(),
                ButtonVariant::Secondary,
                cx,
            )
            .disabled(d.busy || d.checks.is_empty())
            .on_click(move |_, _, cx| plan.update(cx, |store, cx| store.plan_probe(cx))),
        ),
    )
}

fn actions(store: &Entity<SettingsStore>, tr: &Translator, report: &Report, cx: &App) -> Div {
    let d = &store.read(cx).download_diag;
    let generation = d.generation;
    let gap = active_theme(cx).tokens().spacing.sm;
    let mut buttons = h_flex().flex_wrap().gap(gap);
    for (key, active) in [
        ("diagPcDetails", d.show_details),
        ("diagPcPreview", d.preview),
    ] {
        let store = store.clone();
        buttons = buttons.child(
            button(
                key,
                tr.text(key).to_owned(),
                if active {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Secondary
                },
                cx,
            )
            .on_click(move |_, _, cx| {
                store.update(cx, |store, cx| {
                    let d = &mut store.download_diag;
                    if key == "diagPcDetails" {
                        d.show_details = !d.show_details;
                    } else {
                        d.preview = !d.preview;
                    }
                    cx.notify();
                })
            }),
        );
    }
    let mut panel = v_flex()
        .w_full()
        .min_w_0()
        .gap(gap)
        .child(meta_text(cx).child(tr.text_with("diagPcCaptured", &[("time", &d.captured)])))
        .child(buttons);
    if d.preview {
        let text = SharedString::from(report.summary.clone());
        let copy = store.clone();
        let save = store.clone();
        let export_text = text.clone();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if !text.is_empty() {
            let store = store.clone();
            let report_id = report.report_id.clone();
            let summary = text.clone();
            let translator = tr.clone();
            panel = panel.child(
                h_flex().child(
                    button(
                        "diag-explain",
                        tr.text("downloadDiagExplain").to_owned(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        if store
                            .read(cx)
                            .download_diagnostics_current(&report_id, &summary)
                        {
                            crate::explanation::open(
                                report_id.clone(),
                                summary.to_string(),
                                store.clone(),
                                translator.clone(),
                                window,
                                cx,
                            );
                        }
                    }),
                ),
            );
        }
        panel = panel
            .child(meta_text(cx).child(tr.text("diagPcPrivacy").to_owned()))
            .child(body_text(cx).child(text.clone()))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(gap)
                    .child(
                        button(
                            "diag-copy",
                            tr.text("doctorCopyReport").to_owned(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .disabled(text.is_empty())
                        .on_click(move |_, _, cx| {
                            let d = &copy.read(cx).download_diag;
                            if d.generation == generation && d.preview {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                            }
                        }),
                    )
                    .child(
                        loading_button(
                            "diag-export",
                            tr.text("diagPcExport").to_owned(),
                            ButtonVariant::Secondary,
                            d.exporting,
                            cx,
                        )
                        .disabled(d.exporting || export_text.is_empty())
                        .on_click(move |_, _, cx| {
                            save.update(cx, |store, cx| {
                                store.export_diagnostics(generation, export_text.to_string(), cx);
                            })
                        }),
                    ),
            );
    }
    panel
}

pub(super) fn panel(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let tr = ctx.translator.clone();
    SettingsRow::custom(move |_, _, window, cx| {
        let picker = store
            .read(cx)
            .download_diag
            .picker
            .then(|| task_picker(&store, &tr, window, cx));
        let state = store.read(cx);
        let d = &state.download_diag;
        let gap = active_theme(cx).tokens().spacing.sm;
        let mut column = v_flex().min_w_0().w_full().gap(gap);
        if !state.daemon_connected() || !state.download_diag_supported {
            let key = if state.daemon_connected() {
                "diagPcUnsupported"
            } else {
                "diagPcOffline"
            };
            return column.child(body_text(cx).child(tr.text(key).to_owned()));
        }
        let scope = match &d.selected {
            Some(task) => task_label(task, &tr),
            None if d.task_id.is_some() => tr.text("diagPcTask").to_owned(),
            None => tr.text("downloadDiagEnvironment").to_owned(),
        };
        let environment = store.clone();
        let select = store.clone();
        let refresh = store.clone();
        column = column
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .child(ellipsis("diag-scope", scope, cx)),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(gap)
                    .child(
                        button(
                            "diag-environment",
                            tr.text("downloadDiagEnvironment").to_owned(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .disabled(d.task_id.is_none() && !d.picker)
                        .on_click(move |_, _, cx| {
                            environment
                                .update(cx, |store, cx| store.open_download_diagnostics(None, cx))
                        }),
                    )
                    .child(
                        button(
                            "diag-picker",
                            tr.text("diagPcChoose").to_owned(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            select.update(cx, |store, cx| {
                                if store.download_diag.picker {
                                    store.download_diag.picker = false;
                                    cx.notify();
                                } else {
                                    store.download_diag.query.clear();
                                    store.list_diagnostic_tasks(false, cx);
                                }
                            })
                        }),
                    )
                    .child(
                        loading_button(
                            "diag-refresh",
                            tr.text("downloadDiagQuick").to_owned(),
                            ButtonVariant::Primary,
                            d.busy && !d.running,
                            cx,
                        )
                        .disabled(d.busy)
                        .on_click(move |_, _, cx| {
                            refresh.update(cx, |store, cx| store.refresh_download_diagnostics(cx))
                        }),
                    ),
            )
            .children(picker);
        if let Some(key) = d.notice {
            column = column.child(body_text(cx).child(tr.text(key).to_owned()));
        }
        let Some(report) = &d.report else {
            return column;
        };
        let mut normal = Vec::new();
        let mut incomplete = Vec::new();
        for (index, finding) in report.findings.iter().enumerate() {
            match finding.level.as_str() {
                "ok" if known_key(&finding.code, &tr).is_some() => normal.push((index, finding)),
                "warning" | "error" | "info" => {
                    column = column.child(finding_row(finding, index, &store, &tr, cx))
                }
                _ => incomplete.push((index, finding)),
            }
        }
        if report.findings.is_empty() {
            column = column.child(body_text(cx).child(tr.text("downloadDiagUnknown").to_owned()));
        }
        if !normal.is_empty() {
            let toggle = store.clone();
            column = column.child(
                h_flex().child(
                    button(
                        "diag-ok",
                        tr.text_with("diagPcOk", &[("count", &normal.len().to_string())]),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .on_click(move |_, _, cx| {
                        toggle.update(cx, |store, cx| {
                            store.download_diag.show_ok ^= true;
                            cx.notify();
                        })
                    }),
                ),
            );
            if d.show_ok {
                for (index, f) in normal {
                    column = column.child(finding_row(f, index, &store, &tr, cx));
                }
            }
        }
        for (index, f) in incomplete {
            column = column.child(finding_row(f, index, &store, &tr, cx));
        }
        if !report.checks.is_empty() {
            column = column.child(probes(&store, &tr, report, cx));
        }
        column.child(actions(&store, &tr, report, cx))
    })
    .keywords([
        ctx.t("downloadDiagTitle"),
        ctx.t("doctorTitle"),
        ctx.t("settingsCatDoctor"),
        ctx.t("diagPcDesc"),
        ctx.t("downloadDiagQuick"),
        ctx.t("downloadDiagDeep"),
        ctx.t("doctorCopyReport"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_authentication_opens_proxy_credentials_not_connection_limits() {
        for code in [
            "http407",
            "proxyManual",
            "proxyAuto",
            "proxySystem",
            "proxyUnknown",
        ] {
            let target = settings_target(code);
            assert_eq!((target.page, target.tab), ("proxy", ""));
        }
        let limits = settings_target("nearTaskLimit");
        assert_eq!((limits.page, limits.tab), ("download", "connection"));
    }

    #[test]
    fn hidden_links_and_long_unicode_names() {
        for name in [
            "https://example.test/a?secret",
            "MAGNET:?xt=secret",
            "file\nsecret",
            "   ",
        ] {
            assert_eq!(title(name, "Task"), "Task");
        }
        let filename = format!("{}  archive.tar.gz", "下载".repeat(120));
        assert_eq!(title(&filename, "Task"), filename);
    }

    #[test]
    fn sharing_excludes_free_text_unknown_codes_and_values() {
        let tr = fluxdown_ui_i18n::I18nCatalog::load_embedded()
            .expect("embedded translations")
            .translator("en");
        let mut report = Report {
            summary: "https://secret.test/".into(),
            ..Default::default()
        };
        for code in ["queued", "notKnown", "queued\nsecret", "http403"] {
            report.findings.push(Finding {
                code: code.into(),
                value: Some(987654321),
                ..Default::default()
            });
        }
        assert_eq!(summary(&report, &tr), "queued\nhttp403");
    }
}
