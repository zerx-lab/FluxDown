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

use crate::sections::{SectionContext, subscription::format_unix};
use crate::store::SettingsStore;
use crate::store::download_diagnostics::{TaskLabel, guidance};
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
        let created = task.created.clone();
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
                            let d = &store.download_diag;
                            if d.session == session
                                && d.picker
                                && !d.listing
                                && d.choices.iter().any(|t| t.id == id && t.created == created)
                            {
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

fn evidence(f: &Finding, tr: &Translator) -> String {
    let Some(key) = known_key(&f.code, tr).filter(|_| guidance::valid(f)) else {
        return tr.text("downloadDiagUnknown").to_owned();
    };
    match f.value {
        Some(value) => tr.text_with(&key, &[("value", &value.to_string())]),
        None => tr.text(&key).to_owned(),
    }
}

fn finding_row(f: &Finding, tr: &Translator, cx: &App) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended().colors;
    let known = guidance::valid(f);
    let (level, color) = match (known, f.level.as_str()) {
        (true, "error") => ("doctorLevelError", tokens.colors.destructive),
        (true, "warning") => ("doctorLevelWarn", extended.warning),
        (true, "ok") => ("doctorLevelOk", extended.success),
        (true, "info") => ("doctorLevelInfo", tokens.colors.muted_foreground),
        _ => ("downloadDiagUnknown", tokens.colors.muted_foreground),
    };
    let layer = match f.layer.as_str() {
        "device" => "diagPcDevice",
        "network" => "diagPcNetwork",
        "policy" => "diagPcPolicy",
        "task" => "diagPcTask",
        "protocol" => "diagPcProtocol",
        _ => "downloadDiagUnknown",
    };
    let heading = if known {
        format!("{} · {} · {}", tr.text(level), tr.text(layer), f.code)
    } else {
        tr.text("downloadDiagUnknown").to_owned()
    };
    v_flex()
        .w_full()
        .min_w_0()
        .gap(tokens.spacing.xxs)
        .child(meta_text(cx).text_color(color).child(heading))
        .child(body_text(cx).child(evidence(f, tr)))
}

fn limit_rate(code: &str, value: u64) -> String {
    // Queue configuration is already in KiB/s. Widen before converting even u64::MAX.
    let bytes = u128::from(value) * if code == "queueLimit" { 1024 } else { 1 };
    let (unit, divisor) = if bytes >= 1024 * 1024 {
        ("MiB/s", 1024 * 1024)
    } else if bytes >= 1024 {
        ("KiB/s", 1024)
    } else {
        ("B/s", 1)
    };
    let tenths = (bytes * 10 + divisor / 2) / divisor;
    if tenths.is_multiple_of(10) {
        format!("{} {unit}", tenths / 10)
    } else {
        format!("{}.{} {unit}", tenths / 10, tenths % 10)
    }
}

fn instructions(mut panel: Div, key: &str, tr: &Translator, cx: &App) -> Div {
    for (heading, prefix) in [("guideNext", "guideStep"), ("guideVerify", "guideCheck")] {
        panel = panel.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(active_theme(cx).tokens().spacing.xxs)
                .child(meta_text(cx).child(tr.text(heading).to_owned()))
                .child(body_text(cx).child(tr.text(&format!("{prefix}_{key}")).to_owned())),
        );
    }
    panel
}

fn guide_title(key: &str, tr: &Translator, cx: &App) -> Div {
    body_text(cx)
        .font_weight(FontWeight::SEMIBOLD)
        .child(tr.text(&format!("guideTitle_{key}")).to_owned())
}

fn guidance_panel(
    store: &Entity<SettingsStore>,
    tr: &Translator,
    report: &Report,
    cx: &App,
) -> Div {
    let state = store.read(cx);
    let d = &state.download_diag;
    let guide = d.guide(report);
    let theme = active_theme(cx);
    let gap = theme.tokens().spacing.sm;
    let mut panel = v_flex()
        .w_full()
        .min_w_0()
        .gap(gap)
        .child(guide_title(guide.key, tr, cx))
        .child(meta_text(cx).child(tr.text_with("diagPcCaptured", &[("time", &d.captured)])));
    if let Some(f) = guide.primary
        && (matches!(
            f.code.as_str(),
            "queuePosition"
                | "noProgress"
                | "nearTaskLimit"
                | "writeStalled"
                | "directoryCleanup"
                | "directoryFailed"
                | "directoryOk"
                | "btTrackerProxy"
        ) || f.code.starts_with("http")
            || f.code.starts_with("net"))
    {
        panel = panel.child(body_text(cx).child(evidence(f, tr)));
    }
    if let Some(peers) = guide.peers {
        panel = panel.child(
            body_text(cx).child(tr.text_with("guidePeers", &[("value", &peers.to_string())])),
        );
    }
    panel = instructions(panel, guide.key, tr, cx);
    let action = guide.action();
    let shortcut = match action {
        "settings" => Some(("diag-proxy", "settingsCatProxy")),
        "queue" => Some(("diag-queue", "diagPcQueue")),
        "selection" => Some(("diag-selection", "diagPcSelection")),
        _ => None,
    };
    if let Some((id, label)) = shortcut
        && let Some(request) = state.navigation_request(action)
    {
        let store = store.clone();
        let control = h_flex().child(
            button(id, tr.text(label).to_owned(), ButtonVariant::Secondary, cx).on_click(
                move |_, _, cx| {
                    store.update(cx, |store, cx| store.navigate_diagnostics(&request, cx));
                },
            ),
        );
        #[cfg(test)]
        let control = control.debug_selector(move || id.into());
        panel = panel.child(control);
    }
    for (index, f) in guide.alerts().enumerate() {
        if index == 0 {
            panel = panel.child(
                body_text(cx)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr.text("guideOther").to_owned()),
            );
        }
        let color = match f.level.as_str() {
            "error" => theme.tokens().colors.destructive,
            "warning" => theme.extended().colors.warning,
            _ => theme.tokens().colors.foreground,
        };
        panel = panel.child(body_text(cx).text_color(color).child(evidence(f, tr)));
        let secondary = guidance::Guide::new(std::slice::from_ref(f), d.task_id.is_some(), false);
        if !matches!(secondary.key, "unknown" | "directoryOk") {
            panel = panel.child(
                body_text(cx).child(tr.text(&format!("guideStep_{}", secondary.key)).to_owned()),
            );
        }
    }
    for (index, (code, value)) in guide.limits().enumerate() {
        if index == 0 {
            panel = panel.child(meta_text(cx).child(tr.text("guideLimits").to_owned()));
        }
        panel = panel.child(body_text(cx).child(tr.text_with(
            &format!("guideLimit_{code}"),
            &[("value", &limit_rate(code, value))],
        )));
    }
    panel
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
                            cancel.update(cx, |store, cx| {
                                if store.download_diag.generation == generation {
                                    store.cancel_probe(cx);
                                }
                            })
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
            .on_click(move |_, _, cx| {
                plan.update(cx, |store, cx| {
                    if store.download_diag.generation == generation {
                        store.plan_probe(cx);
                    }
                })
            }),
        ),
    )
}

fn actions(store: &Entity<SettingsStore>, tr: &Translator, report: &Report, cx: &App) -> Div {
    let d = &store.read(cx).download_diag;
    let generation = d.generation;
    let gap = active_theme(cx).tokens().spacing.sm;
    let mut buttons = h_flex().flex_wrap().gap(gap);
    for (key, active) in [
        ("guideDetails", d.show_details),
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
                    if d.generation != generation || d.report.is_none() {
                        return;
                    }
                    if key == "guideDetails" {
                        d.show_details = !d.show_details;
                    } else {
                        d.preview = !d.preview;
                    }
                    cx.notify();
                })
            }),
        );
    }
    #[cfg(test)]
    let buttons = buttons.debug_selector(|| "diag-report-controls".into());
    let mut panel = v_flex().w_full().min_w_0().gap(gap).child(buttons);
    if d.show_details {
        let mut details = v_flex().w_full().min_w_0().gap(gap);
        #[cfg(test)]
        {
            details = details.debug_selector(|| "diag-evidence".into());
        }
        if report.findings.is_empty() {
            details = details.child(body_text(cx).child(tr.text("downloadDiagUnknown").to_owned()));
        }
        for finding in &report.findings {
            details = details.child(finding_row(finding, tr, cx));
        }
        panel = panel.child(details);
    }
    if d.preview {
        let text = SharedString::from(report.summary.clone());
        let copy = store.clone();
        let save = store.clone();
        let export_text = text.clone();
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
    let mut row = SettingsRow::custom(move |_, _, window, cx| {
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
                            tr.text(if d.report.is_some() {
                                "guideRefresh"
                            } else {
                                "downloadDiagQuick"
                            })
                            .to_owned(),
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
        if d.notice == Some("diagPcMissing") && d.task_id.is_some() {
            return instructions(
                column.child(guide_title("taskMissing", &tr, cx)),
                "taskMissing",
                &tr,
                cx,
            );
        }
        if let Some(key) = d.notice {
            column = column.child(body_text(cx).child(tr.text(key).to_owned()));
        }
        let Some(report) = &d.report else {
            return column;
        };
        column = column.child(guidance_panel(&store, &tr, report, cx));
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
    ]);
    row.title = ctx.t("downloadDiagTitle");
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_use_their_source_units_without_overflow() {
        assert_eq!(limit_rate("taskLimit", 999), "999 B/s");
        assert_eq!(limit_rate("btLimit", 1536), "1.5 KiB/s");
        assert_eq!(limit_rate("queueLimit", 100), "100 KiB/s");
        assert_eq!(limit_rate("globalLimit", 1_048_576), "1 MiB/s");
        assert_eq!(
            limit_rate("queueLimit", u64::MAX),
            "18014398509481984 MiB/s"
        );
    }

    #[gpui::test]
    fn guide_click_dispatches_the_current_task_destination(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, IntoElement, Render, point, px};
        use std::{cell::RefCell, rc::Rc};

        struct Panel(Entity<SettingsStore>, Translator);

        impl Render for Panel {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let report = self.0.read(cx).download_diag.report.as_ref().unwrap();
                guidance_panel(&self.0, &self.1, report, cx)
            }
        }

        cx.update(gpui_component::init);
        cx.update(fluxdown_ui_theme::init);
        let catalog =
            fluxdown_ui_i18n::I18nCatalog::load_embedded().expect("embedded translations");
        for (code, level, action, selector) in [
            ("queued", "info", "queue", "diag-queue"),
            ("selectionPending", "warning", "selection", "diag-selection"),
        ] {
            let events = Rc::new(RefCell::new(Vec::new()));
            let received = events.clone();
            let tr = catalog.translator("en");
            let (_, cx) = cx.add_window_view(move |_, cx| {
                let store = cx.new(|cx| {
                    let mut store = SettingsStore::new(std::sync::Arc::new(crate::store::NullPort));
                    store.replace_snapshot(
                        &fluxdown_protocol::AgentSnapshot {
                            daemon_connected: true,
                            ..Default::default()
                        },
                        cx,
                    );
                    store.download_diag_supported = true;
                    let d = &mut store.download_diag;
                    d.visible = true;
                    d.task_id = Some("a".into());
                    d.selected = Some(TaskLabel {
                        id: "a".into(),
                        created: "100".into(),
                        name: String::new(),
                        status: 4,
                    });
                    d.report = Some(Report {
                        report_id: "one".into(),
                        task_id: Some("a".into()),
                        findings: vec![Finding {
                            code: code.into(),
                            layer: "task".into(),
                            level: level.into(),
                            action: Some(action.into()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    });
                    store
                });
                cx.subscribe(
                    &store,
                    move |_, _, event: &crate::DownloadDiagnosticsAction, _| {
                        received.borrow_mut().push(event.clone());
                    },
                )
                .detach();
                Panel(store, tr)
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let control = cx.debug_bounds(selector).expect("navigation button");
            cx.simulate_click(
                point(control.origin.x + px(12.), control.origin.y + px(10.)),
                gpui::Modifiers::default(),
            );
            let events = events.borrow();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].task_id, "a");
            assert_eq!(events[0].action, action);
        }
    }

    #[gpui::test]
    fn technical_evidence_toggles_without_hiding_guidance(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, IntoElement, Render, point, px};

        struct Panel(Entity<SettingsStore>, Translator);

        impl Render for Panel {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let report = self.0.read(cx).download_diag.report.as_ref().unwrap();
                v_flex()
                    .w(px(340.))
                    .child(
                        guidance_panel(&self.0, &self.1, report, cx)
                            .debug_selector(|| "diag-instructions".into()),
                    )
                    .child(actions(&self.0, &self.1, report, cx))
            }
        }

        cx.update(gpui_component::init);
        cx.update(fluxdown_ui_theme::init);
        let (_, cx) = cx.add_window_view(|_, cx| {
            let store = cx.new(|_| {
                let mut store = SettingsStore::new(std::sync::Arc::new(crate::store::NullPort));
                store.download_diag.task_id = Some("a".into());
                store.download_diag.report = Some(Report {
                    report_id: "one".into(),
                    task_id: Some("a".into()),
                    findings: vec![Finding {
                        code: "http403".into(),
                        layer: "task".into(),
                        level: "error".into(),
                        value: Some(403),
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                store
            });
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
            let tr = fluxdown_ui_i18n::I18nCatalog::load_embedded()
                .expect("embedded translations")
                .translator("en");
            Panel(store, tr)
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("diag-evidence").is_none());
        for expanded in [true, false] {
            let controls = cx.debug_bounds("diag-report-controls").unwrap();
            let guide = cx.debug_bounds("diag-instructions").unwrap();
            assert!(guide.origin.y + guide.size.height <= controls.origin.y);
            cx.simulate_click(
                point(controls.origin.x + px(12.), controls.origin.y + px(10.)),
                gpui::Modifiers::default(),
            );
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(cx.debug_bounds("diag-evidence").is_some(), expanded);
            assert!(cx.debug_bounds("diag-instructions").is_some());
        }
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
