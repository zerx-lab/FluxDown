//! Host-authorized inbox. The search catalog builds every section, so only the actual row
//! renderer may request a snapshot. Scans return an acknowledgement, not a polling lease.

mod rules;

use fluxdown_protocol::{
    ApplicationErrorCode, DropFolderConfigure, DropFolderRejection, DropFolderRetry,
    DropFolderStatus,
};
use fluxdown_ui_components::{
    ButtonVariant, DialogIntent, FluxIcon, dialog_footer, dialog_title, icon_button, toast,
    tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, ClipboardItem, Div, Entity, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::{Disableable as _, Icon, WindowExt as _, h_flex, switch::Switch, v_flex};

use super::SectionContext;
use crate::store::SettingsStore;
use crate::store::drop_folder::{Action, Detail, Failure, LOAD, Operation, State};
use crate::ui::{
    SettingsRow, SettingsSection, body_text, meta_text, row_button, row_loading_button,
};

pub(super) fn section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let store = ctx.store();
    let snapshot = store.read(cx);
    let state = &snapshot.drop_folder;
    if state.status.as_ref().is_none_or(|status| !status.available) {
        if snapshot.should_open_drop_folder() {
            // 搜索索引也构造小节；只让实际显示的下载页请求一次部署状态。
            return SettingsSection::new().row(SettingsRow::custom(move |_, _, _, cx| {
                open_if_needed(&store, cx);
                gpui::div()
            }));
        }
        if state.status.is_some() || (!snapshot.in_flight(LOAD) && state.error.is_none()) {
            return SettingsSection::new();
        }
    }
    let translator = ctx.translator.clone();
    let mut row = SettingsRow::custom(move |_, _, _, cx| {
        open_if_needed(&store, cx);
        render(&store, &translator, cx)
    })
    .keywords([
        ctx.t("dropFolderBtEnabled"),
        ctx.t("dropRuleTitle"),
        ctx.t("dropFolderRescan"),
        ctx.t("dropFolderRetry"),
        ctx.t("dropFolderPublish"),
    ]);
    row.title = ctx.t("dropFolderEnabled");
    SettingsSection::new()
        .title(ctx.t("dropFolderTitle"))
        .row(row)
}

fn text(translator: &Translator, key: &str) -> SharedString {
    translator.text(key).to_owned().into()
}

fn open_if_needed(store: &Entity<SettingsStore>, cx: &mut App) {
    let snapshot = store.read(cx);
    if snapshot.should_open_drop_folder() {
        let request = snapshot.drop_folder.request;
        store.update(cx, |store, cx| {
            store.request_drop_folder(Action::Open, request, cx);
        });
    }
}

fn code_text(translator: &Translator, code: &str) -> SharedString {
    let key = format!("dropFolderCode_{code}");
    let label = translator.text(&key);
    if label == key {
        text(translator, "dropFolderCode_failed")
    } else {
        label.to_owned().into()
    }
}

fn error_key(failure: Failure) -> &'static str {
    let Failure::Rpc(code) = failure else {
        return "dropFolderInterrupted";
    };
    match code {
        ApplicationErrorCode::Unauthorized => "dropFolderUnauthorized",
        ApplicationErrorCode::Timeout => "dropFolderTimeout",
        ApplicationErrorCode::Unavailable => "dropFolderOffline",
        ApplicationErrorCode::Unsupported => "dropFolderCode_unsupported",
        ApplicationErrorCode::Conflict => "dropFolderCode_conflict",
        ApplicationErrorCode::InvalidArgument => "dropFolderCode_invalid",
        _ => "dropFolderCode_failed",
    }
}

fn notice(state: &State, pending: bool, translator: &Translator) -> Option<SharedString> {
    if let Operation::Retry(id) = &state.operation {
        let (key, reason) = match state.error {
            Some(code) => ("dropFolderRetryFailed", translator.text(error_key(code))),
            None if pending => ("dropFolderRetryPending", ""),
            None => ("dropFolderRetryAccepted", ""),
        };
        return Some(
            translator
                .text_with(key, &[("taskId", id), ("reason", reason)])
                .into(),
        );
    }
    if let Some(error) = state.error {
        return Some(text(translator, error_key(error)));
    }
    let key = match (&state.operation, pending) {
        (Operation::Enable(_) | Operation::Bt(_) | Operation::Rules, true) => {
            "dropFolderConfiguring"
        }
        (Operation::Rules, false) => "dropRuleSaved",
        (Operation::Enable(true), false) => "dropFolderEnabledDone",
        (Operation::Enable(false), false) => "dropFolderDisabledDone",
        (Operation::Bt(true), false) => "dropFolderBtEnabledDone",
        (Operation::Bt(false), false) => "dropFolderBtDisabledDone",
        (Operation::Rescan, true) => "dropFolderRescanning",
        (Operation::Rescan, false) => "dropFolderAccepted",
        (_, true) => "dropFolderRefreshing",
        (_, false) => return None,
    };
    Some(text(translator, key))
}

fn render(store: &Entity<SettingsStore>, translator: &Translator, cx: &App) -> Div {
    let snapshot = store.read(cx);
    let state = &snapshot.drop_folder;
    let tokens = active_theme(cx).tokens();
    let mut column = v_flex().w_full().min_w_0().gap(tokens.spacing.sm);
    let warning = |label| {
        meta_text(cx)
            .text_color(tokens.colors.destructive)
            .child(label)
    };
    let feedback = notice(state, snapshot.in_flight(LOAD), translator);
    if !snapshot.daemon_connected() {
        let message = feedback
            .filter(|_| state.error == Some(Failure::Rpc(ApplicationErrorCode::Unavailable)))
            .unwrap_or_else(|| text(translator, "dropFolderOffline"));
        return column.child(warning(message));
    }
    let status = state.status.as_ref().filter(|s| s.available);
    if let Some(status) = status {
        column = column.child(settings(store, translator, status, cx));
    }
    column = column.child(actions(store, translator, status, cx));
    if let Some(label) = feedback {
        column = column.child(if state.error.is_some() {
            warning(label)
        } else {
            meta_text(cx).child(label)
        });
    }
    let Some(status) = status else {
        return column;
    };
    column = column.child(summary(translator, status, cx));
    if !status.rejections.is_empty() || state.before.is_some() {
        column = column.child(rejections(store, translator, status, cx));
    }
    results(column, store, translator, status, cx)
}

fn disclosure(
    store: &Entity<SettingsStore>,
    detail: Detail,
    id: &'static str,
    label: SharedString,
    cx: &App,
) -> Div {
    let expanded = store.read(cx).drop_folder.expanded.contains(&detail);
    let store = store.clone();
    let icon = if expanded {
        FluxIcon::ChevronDown
    } else {
        FluxIcon::ChevronRight
    };
    h_flex().child(
        row_button(id, label, ButtonVariant::Link, cx)
            .child(Icon::new(icon).size(active_theme(cx).extended().icon.sm))
            .on_click(move |_, _, cx| {
                store.update(cx, |store, cx| {
                    let open = &mut store.drop_folder.expanded;
                    if !open.remove(&detail) {
                        open.insert(detail);
                    }
                    cx.notify();
                });
            }),
    )
}

fn guide(store: &Entity<SettingsStore>, translator: &Translator, cx: &App) -> Div {
    let detail = Detail::Publish;
    let label = "dropFolderPublish";
    let steps = [
        "dropFolderPublishWrite",
        "dropFolderPublishRename",
        "dropFolderPublishReady",
        "dropFolderPublishKeep",
    ];
    let mut column = v_flex()
        .w_full()
        .gap(active_theme(cx).tokens().spacing.xs)
        .child(disclosure(
            store,
            detail,
            label,
            text(translator, label),
            cx,
        ));
    if store.read(cx).drop_folder.expanded.contains(&detail) {
        for step in steps {
            column = column.child(meta_text(cx).child(text(translator, step)));
        }
    }
    column
}

fn authorization_blocked(status: &DropFolderStatus) -> bool {
    !status.available
        || matches!(
            status.issue.as_str(),
            "permission" | "identity" | "failed" | "invalid"
        )
}

fn bt_hint(status: &DropFolderStatus, global_bt: bool) -> Option<&'static str> {
    match (global_bt, status.rules_enabled, status.bt_enabled) {
        (false, _, true) => Some("dropFolderBtPausedGlobal"),
        (false, _, false) => Some("dropFolderCode_bt_disabled"),
        (true, false, true) => Some("dropFolderBtPausedRules"),
        (true, false, false) => Some("dropFolderCode_rules_disabled"),
        (true, true, _) => None,
    }
}

fn settings(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    status: &DropFolderStatus,
    cx: &App,
) -> Div {
    let snapshot = store.read(cx);
    let busy = snapshot.is_busy(LOAD);
    let tokens = active_theme(cx).tokens();
    let expanded = snapshot.drop_folder.expanded.contains(&Detail::Paths);
    let t = |key| text(translator, key);
    let mut column = v_flex()
        .w_full()
        .min_w_0()
        .gap(tokens.spacing.sm)
        .child(path(
            "drop-folder-input",
            t("dropFolderInput"),
            &status.input,
            expanded,
            translator,
            cx,
        ))
        .child(path(
            "drop-folder-output",
            t("dropFolderOutput"),
            &status.output,
            expanded,
            translator,
            cx,
        ))
        .child(disclosure(
            store,
            Detail::Paths,
            "drop-folder-paths",
            t(if expanded {
                "dropFolderHidePath"
            } else {
                "dropFolderShowPath"
            }),
            cx,
        ));
    if !status.issue.is_empty() {
        column = column.child(
            meta_text(cx)
                .text_color(tokens.colors.destructive)
                .child(code_text(translator, &status.issue)),
        );
    }
    column = column
        .child(toggle(store, translator, status, false, busy, cx))
        .child(meta_text(cx).child(t("dropFolderRisk")))
        .child(rules::row(
            store,
            translator,
            status.rules_enabled,
            busy,
            cx,
        ))
        .child(toggle(store, translator, status, true, busy, cx));
    if let Some(hint) = bt_hint(status, snapshot.daemon_bool("bt_enabled")) {
        column = column.child(meta_text(cx).child(t(hint)));
    }
    column.child(guide(store, translator, cx))
}

// GPUI's normal word wrapping need not break a single long component. Give the flex
// layout bounded pieces and let the actual row width determine where lines end.
fn path_fragments(value: &str) -> impl Iterator<Item = &str> {
    value.split_inclusive(['/', '\\']).flat_map(|mut part| {
        std::iter::from_fn(move || {
            if part.is_empty() {
                return None;
            }
            let boundary = part
                .char_indices()
                .skip(16)
                .find(|&(index, ch)| {
                    !matches!(
                        ch,
                        '\u{200d}' | '\u{300}'..='\u{36f}' | '\u{fe00}'..='\u{fe0f}'
                            | '\u{1f3fb}'..='\u{1f3ff}'
                    ) && !part
                        .get(..index)
                        .is_some_and(|head| head.ends_with('\u{200d}'))
                })
                .map_or(part.len(), |(index, _)| index);
            let (fragment, remaining) = part.split_at_checked(boundary)?;
            part = remaining;
            Some(fragment)
        })
    })
}

fn wrapped_path(container: Div, value: &str) -> Div {
    container
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .children(path_fragments(value).map(|fragment| {
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(SharedString::from(fragment.to_owned()))
        }))
}

fn path(
    id: &'static str,
    label: SharedString,
    value: &str,
    expanded: bool,
    translator: &Translator,
    cx: &App,
) -> Div {
    let full = SharedString::from(value.to_owned());
    let theme = active_theme(cx);
    let row = h_flex()
        .w_full()
        .min_w_0()
        .gap(theme.tokens().spacing.sm)
        .child(meta_text(cx).flex_shrink_0().child(label));
    if expanded {
        let copy = text(translator, "apiServiceCopy");
        let copied = text(translator, "mobilePathCopied");
        return v_flex()
            .w_full()
            .min_w_0()
            .gap(theme.tokens().spacing.xxs)
            .child(
                row.child(
                    icon_button(
                        id,
                        copy.clone(),
                        Icon::new(FluxIcon::Copy).size(theme.extended().icon.sm),
                        ButtonVariant::Ghost,
                        cx,
                    )
                    .tooltip(move |window, cx| tooltip_view(copy.clone(), window, cx))
                    .on_click(move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(full.to_string()));
                        window.push_notification(toast::success(copied.clone()), cx);
                    }),
                ),
            )
            .child(wrapped_path(body_text(cx), value));
    }
    row.child(
        body_text(cx)
            .id(id)
            .flex_1()
            .min_w_0()
            .truncate()
            .text_ellipsis_middle()
            .child(full.clone())
            .tooltip(move |window, cx| tooltip_view(full.clone(), window, cx)),
    )
}

fn actions(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    status: Option<&DropFolderStatus>,
    cx: &App,
) -> Div {
    let snapshot = store.read(cx);
    let state = &snapshot.drop_folder;
    let request = state.request;
    let busy = snapshot.is_busy(LOAD);
    let tokens = active_theme(cx).tokens();
    let refresh = store.clone();
    let mut buttons = h_flex().flex_wrap().gap(tokens.spacing.sm).child(
        row_loading_button(
            "drop-folder-refresh",
            text(translator, "dropFolderRefresh"),
            ButtonVariant::Secondary,
            busy && state.operation == Operation::Refresh,
            cx,
        )
        .disabled(busy)
        .on_click(move |_, _, cx| {
            refresh.update(cx, |store, cx| {
                store.request_drop_folder(Action::Refresh, request, cx);
            });
        }),
    );
    let Some(status) = status else {
        return buttons;
    };
    let rescan = store.clone();
    buttons = buttons.child(
        row_loading_button(
            "drop-folder-rescan",
            text(translator, "dropFolderRescan"),
            ButtonVariant::Secondary,
            busy && state.error.is_none() && state.operation == Operation::Rescan,
            cx,
        )
        .disabled(busy || !status.enabled || status.scanning)
        .on_click(move |_, _, cx| {
            rescan.update(cx, |store, cx| {
                store.request_drop_folder(Action::Rescan, request, cx);
            });
        }),
    );
    v_flex()
        .w_full()
        .gap(tokens.spacing.xs)
        .child(buttons)
        .child(meta_text(cx).child(text(translator, "dropFolderRescanHint")))
}

fn summary(translator: &Translator, status: &DropFolderStatus, cx: &App) -> Div {
    let mut column = v_flex().w_full().gap(active_theme(cx).tokens().spacing.xs);
    if status.scan_id == 0 {
        column = column.child(body_text(cx).child(text(translator, "dropFolderNotScanned")));
    } else {
        column = column
            .child(body_text(cx).child(translator.text_with(
                "dropFolderSummary",
                &[
                    ("scanId", &status.scan_id.to_string()),
                    ("created", &status.created.to_string()),
                    ("duplicates", &status.duplicates.to_string()),
                    ("failed", &status.failed.to_string()),
                    ("waiting", &status.waiting.to_string()),
                ],
            )))
            .child(meta_text(cx).child(text(translator, "dropFolderSummaryHint")));
    }
    if status.scanning {
        column = column.child(body_text(cx).child(text(translator, "dropFolderScanning")));
    }
    column
}

fn location(translator: &Translator, file: &str, line: u32) -> Option<SharedString> {
    if file.is_empty() {
        return None;
    }
    Some(if line == 0 {
        translator
            .text_with("dropFolderFile", &[("file", file)])
            .into()
    } else {
        translator
            .text_with(
                "dropFolderLine",
                &[("file", file), ("line", &line.to_string())],
            )
            .into()
    })
}

fn rejection_info(translator: &Translator, rejection: &DropFolderRejection, cx: &App) -> Div {
    let task = SharedString::from(
        translator.text_with("dropFolderTask", &[("taskId", &rejection.task_id)]),
    );
    let copy = text(translator, "dropFolderCopyTask");
    let copied = text(translator, "dropFolderCopied");
    let id = rejection.task_id.clone();
    let mut info = v_flex()
        .min_w_0()
        .flex_1()
        .gap(active_theme(cx).tokens().spacing.xxs);
    if let Some(source) = location(translator, &rejection.file, rejection.line) {
        info = info.child(body_text(cx).child(source));
    }
    info.child(meta_text(cx).child(code_text(translator, &rejection.code)))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(active_theme(cx).tokens().spacing.xs)
                .child(
                    meta_text(cx)
                        .id(SharedString::from(format!("drop-task-{id}")))
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_ellipsis_middle()
                        .child(task.clone())
                        .tooltip(move |window, cx| tooltip_view(task.clone(), window, cx)),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("drop-copy-{id}")),
                        copy.clone(),
                        Icon::new(FluxIcon::Copy).size(active_theme(cx).extended().icon.sm),
                        ButtonVariant::Ghost,
                        cx,
                    )
                    .tooltip(move |window, cx| tooltip_view(copy.clone(), window, cx))
                    .on_click(move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                        window.push_notification(toast::success(copied.clone()), cx);
                    }),
                ),
        )
}

fn rejections(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    status: &DropFolderStatus,
    cx: &App,
) -> Div {
    let snapshot = store.read(cx);
    let state = &snapshot.drop_folder;
    let request = state.request;
    let busy = snapshot.is_busy(LOAD);
    let allowed = status.enabled
        && status.bt_enabled
        && !authorization_blocked(status)
        && snapshot.daemon_bool("bt_enabled")
        && status.rules_enabled;
    let tokens = active_theme(cx).tokens();
    let t = |key| text(translator, key);
    let mut column = v_flex()
        .w_full()
        .min_w_0()
        .gap(tokens.spacing.sm)
        .child(body_text(cx).child(t("dropFolderRejections")));
    for rejection in &status.rejections {
        let retry_store = store.clone();
        let retry = DropFolderRetry {
            generation: status.generation,
            task_id: rejection.task_id.clone(),
            revision: rejection.revision,
        };
        let pending = state.error.is_none()
            && matches!(&state.operation, Operation::Retry(id) if id == &retry.task_id);
        column = column.child(
            h_flex()
                .w_full()
                .gap(tokens.spacing.sm)
                .child(rejection_info(translator, rejection, cx))
                .child(
                    row_loading_button(
                        SharedString::from(format!("drop-folder-retry-{}", rejection.task_id)),
                        t("dropFolderRetry"),
                        ButtonVariant::Secondary,
                        busy && pending,
                        cx,
                    )
                    .disabled(busy || !allowed)
                    .on_click(move |_, _, cx| {
                        retry_store.update(cx, |store, cx| {
                            store.request_drop_folder(Action::Retry(retry.clone()), request, cx);
                        });
                    }),
                ),
        );
    }
    if state.before.is_none() && status.next_before.is_none() {
        return column;
    }
    let mut pages = h_flex().flex_wrap().gap(tokens.spacing.sm);
    for (button, key, page, loading) in [
        (
            "drop-folder-first",
            "dropFolderFirst",
            state.before.map(|_| None),
            state.operation == Operation::First,
        ),
        (
            "drop-folder-next",
            "dropFolderNext",
            status.next_before.map(Some),
            state.operation == Operation::Next,
        ),
    ] {
        if let Some(before) = page {
            let page_store = store.clone();
            pages = pages.child(
                row_loading_button(
                    button,
                    t(key),
                    ButtonVariant::Secondary,
                    busy && loading,
                    cx,
                )
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    page_store.update(cx, |store, cx| {
                        store.request_drop_folder(Action::Page(before), request, cx);
                    });
                }),
            );
        }
    }
    column.child(pages)
}

fn routine(code: &str) -> bool {
    matches!(code, "created" | "duplicate")
}

fn results(
    mut column: Div,
    store: &Entity<SettingsStore>,
    translator: &Translator,
    status: &DropFolderStatus,
    cx: &App,
) -> Div {
    if status.results.is_empty() {
        return column;
    }
    let tokens = active_theme(cx).tokens();
    let rows = status.results.iter().take(50);
    let row = |result: &fluxdown_protocol::DropFolderResult| {
        h_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .children(
                location(translator, &result.file, result.line)
                    .map(|source| body_text(cx).child(source)),
            )
            .child(
                meta_text(cx)
                    .min_w_0()
                    .flex_1()
                    .child(code_text(translator, &result.code)),
            )
    };
    let mut failures = rows.clone().filter(|r| !routine(&r.code)).peekable();
    if failures.peek().is_some() {
        column = column
            .child(body_text(cx).child(text(translator, "dropFolderResults")))
            .children(failures.map(row));
    }
    let mut details = rows.filter(|r| routine(&r.code)).peekable();
    if details.peek().is_some() {
        let expanded = store
            .read(cx)
            .drop_folder
            .expanded
            .contains(&Detail::Routine);
        let label = if expanded {
            "dropFolderHideDetails"
        } else {
            "dropFolderResultDetails"
        };
        column = column.child(disclosure(
            store,
            Detail::Routine,
            "drop-folder-routine",
            text(translator, label),
            cx,
        ));
        if expanded {
            column = column.children(details.map(row));
        }
    }
    column
}

fn can_toggle(status: &DropFolderStatus, bt: bool, global_bt: bool) -> bool {
    let granted = if bt {
        status.bt_enabled
    } else {
        status.enabled
    };
    granted
        || (!authorization_blocked(status)
            && (!bt || (status.enabled && status.rules_enabled && global_bt)))
}

fn toggle(
    store: &Entity<SettingsStore>,
    translator: &Translator,
    status: &DropFolderStatus,
    bt: bool,
    busy: bool,
    cx: &App,
) -> Div {
    let (id, label, checked) = if bt {
        ("drop-folder-bt", "dropFolderBtEnabled", status.bt_enabled)
    } else {
        ("drop-folder-enabled", "dropFolderEnabled", status.enabled)
    };
    let snapshot = store.read(cx);
    let allowed = can_toggle(status, bt, snapshot.daemon_bool("bt_enabled"));
    let request = snapshot.drop_folder.request;
    let generation = status.generation;
    let store = store.clone();
    let translator = translator.clone();
    h_flex()
        .w_full()
        .gap(active_theme(cx).tokens().spacing.sm)
        .child(
            body_text(cx)
                .flex_1()
                .min_w_0()
                .child(text(&translator, label)),
        )
        .child(
            Switch::new(id)
                .checked(checked)
                .disabled(busy || !allowed)
                .on_click(move |checked: &bool, window, cx| {
                    let params = DropFolderConfigure {
                        generation,
                        enabled: bt || *checked,
                        bt_enabled: bt && *checked,
                        confirm_bt: false,
                    };
                    if params.bt_enabled {
                        confirm_bt(store.clone(), &translator, params, request, window, cx);
                    } else {
                        store.update(cx, |store, cx| {
                            store.request_drop_folder(Action::Configure(params), request, cx);
                        });
                    }
                }),
        )
}

fn confirm_bt(
    store: Entity<SettingsStore>,
    translator: &Translator,
    params: DropFolderConfigure,
    request: u64,
    window: &mut Window,
    cx: &mut App,
) {
    let title = text(translator, "dropFolderBtEnabled");
    let description = text(translator, "dropFolderBtConfirm");
    let cancel = text(translator, "cancel");
    let confirm = text(translator, "confirm");
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let store = store.clone();
        let params = params.clone();
        alert
            .title(dialog_title(title.clone(), cx))
            .description(description.clone())
            .footer(dialog_footer(
                Some(cancel.clone()),
                confirm.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, _, cx| {
                let confirmed = DropFolderConfigure {
                    confirm_bt: true,
                    ..params
                };
                store.update(cx, |store, cx| {
                    store.request_drop_folder(Action::Configure(confirmed), request, cx);
                });
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use super::{bt_hint, can_toggle, location, notice, path_fragments, routine, wrapped_path};
    use crate::store::drop_folder::{Failure, Operation, State};
    use fluxdown_protocol::{ApplicationErrorCode, DropFolderStatus};
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{TestAppContext, px};

    #[test]
    fn path_wrap_keeps_components_spaces_and_unicode_intact() {
        let long = format!("/Volumes/External  Disk/{}/收件箱  ", "a".repeat(255));
        let parts: Vec<_> = path_fragments(&long).collect();
        assert_eq!(parts.concat(), long);
        assert!(parts.iter().all(|part| part.chars().count() <= 16));
        let unicode = "123456789012345e\u{301}/123456789012345\u{1f469}\u{200d}\u{1f4bb}/目录";
        let parts: Vec<_> = path_fragments(unicode).collect();
        assert_eq!(parts.concat(), unicode);
        assert!(parts.iter().any(|s| s.contains("e\u{301}")));
        assert!(
            parts
                .iter()
                .any(|s| s.contains("\u{1f469}\u{200d}\u{1f4bb}"))
        );
    }

    #[gpui::test]
    fn expanded_path_uses_more_rows_as_the_view_narrows(cx: &mut TestAppContext) {
        use gpui::{
            Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
            Window, div,
        };

        struct Paths;

        impl Render for Paths {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let path = format!("/Volumes/My  Drive/{}/tail", "a".repeat(200));
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div().w(px(520.)).child(
                            wrapped_path(div(), &path).debug_selector(|| "wide-path".into()),
                        ),
                    )
                    .child(
                        div().w(px(260.)).child(
                            wrapped_path(div(), &path).debug_selector(|| "narrow-path".into()),
                        ),
                    )
            }
        }

        let (_, cx) = cx.add_window_view(|_, _| Paths);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let wide = cx.debug_bounds("wide-path").unwrap();
        let narrow = cx.debug_bounds("narrow-path").unwrap();
        assert!(narrow.size.width <= px(260.));
        assert!(narrow.size.height > wide.size.height);
    }

    #[test]
    fn directory_fault_blocks_new_grants_but_not_revocation() {
        let mut status = DropFolderStatus {
            available: true,
            rules_enabled: true,
            ..Default::default()
        };
        for issue in ["permission", "identity", "failed"] {
            status.issue = issue.into();
            status.enabled = false;
            status.bt_enabled = false;
            assert!(!can_toggle(&status, false, true));
            status.enabled = true;
            assert!(can_toggle(&status, false, false));
            assert!(!can_toggle(&status, true, true));
            status.bt_enabled = true;
            assert!(can_toggle(&status, true, false));
        }
    }

    #[test]
    fn a_paused_bt_grant_can_be_revoked_without_disabling_http() {
        let mut status = DropFolderStatus {
            available: true,
            enabled: true,
            bt_enabled: true,
            ..Default::default()
        };
        assert_eq!(bt_hint(&status, false), Some("dropFolderBtPausedGlobal"));
        assert_eq!(bt_hint(&status, true), Some("dropFolderBtPausedRules"));
        assert!(can_toggle(&status, true, true));
        status.bt_enabled = false;
        assert!(!can_toggle(&status, true, true));
        status.rules_enabled = true;
        assert!(!can_toggle(&status, true, false));
        assert!(can_toggle(&status, true, true));
    }

    #[test]
    fn only_routine_outcomes_can_disappear_behind_the_disclosure() {
        for code in ["incomplete", "invalid", "duplicate_torrent", "future_issue"] {
            assert!(!routine(code));
        }
        assert!(routine("duplicate"));
        assert!(routine("created"));
    }

    #[test]
    fn sources_distinguish_text_lines_torrents_and_legacy_receipts() {
        let catalog = I18nCatalog::load_embedded().unwrap_or_else(|error| panic!("{error}"));
        for locale in ["zh", "en"] {
            let translator = catalog.translator(locale);
            let line = location(&translator, "abcde", 27).unwrap();
            assert!(line.contains("abcde") && line.contains("27"));
            let file = location(&translator, "abcde", 0).unwrap();
            assert!(file.contains("abcde") && !file.contains('0'));
            assert!(location(&translator, "", 27).is_none());
        }
    }

    #[test]
    fn retry_notice_identifies_the_original_task_even_when_a_receipt_disappears() {
        let catalog = I18nCatalog::load_embedded().unwrap_or_else(|error| panic!("{error}"));
        let t = catalog.translator("en");
        let id = "01a28e8e-3e44-76e7-a6ce-5ca332e63eca";
        let mut state = State {
            operation: Operation::Retry(id.into()),
            ..Default::default()
        };
        let pending = notice(&state, true, &t).unwrap();
        let accepted = notice(&state, false, &t).unwrap();
        assert!(pending.contains(id) && accepted.contains(id));
        assert_ne!(pending, accepted);
        state.error = Some(Failure::Rpc(ApplicationErrorCode::Timeout));
        let failed = notice(&state, false, &t).unwrap();
        assert!(failed.contains(id) && failed.contains(t.text("dropFolderTimeout")));
        assert_ne!(failed, accepted);
    }

    #[test]
    fn reconciled_retry_warns_about_the_lost_receipt_not_an_offline_service() {
        let catalog = I18nCatalog::load_embedded().unwrap_or_else(|error| panic!("{error}"));
        let id = "01a28e8e-3e44-76e7-a6ce-5ca332e63eca";
        let state = State {
            status: Some(DropFolderStatus::default()),
            operation: Operation::Retry(id.into()),
            error: Some(Failure::Interrupted),
            ..Default::default()
        };
        for locale in ["en", "zh"] {
            let t = catalog.translator(locale);
            let label = notice(&state, false, &t).unwrap();
            assert!(label.contains(id));
            assert!(label.contains(t.text("dropFolderInterrupted")));
            assert!(!label.contains(t.text("dropFolderOffline")));
        }
    }
}
