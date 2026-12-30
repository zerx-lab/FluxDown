//! macOS subscription transfers stay on this client; the port receives portable rows only.

use super::{
    RssView, status_badge,
    transfer_file::{Export, FAILED, Preview, Status, reconcile},
};
use fluxdown_protocol::method;
use fluxdown_ui_components::{
    BusyExt as _, DialogIntent, FluxIcon, dialog_footer, dialog_scroll_body, dialog_title, toast,
    tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AnyElement, App, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement, PathPromptOptions, SharedString, StatefulInteractiveElement as _, Styled,
    Window, div, px,
};
use gpui_component::{
    Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use serde_json::{Value, json};
use std::{
    fs, future::Future, io::Write as _, os::unix::fs::OpenOptionsExt as _, path::Path, sync::Arc,
};

const TRANSFER: &str = method::DAEMON_RSS_TRANSFER;

enum Outcome {
    Cancelled,
    Preview(Preview),
    Export(Export),
    Imported(Vec<Status>),
    Saved(Arc<Export>),
}

impl Status {
    fn key(self) -> &'static str {
        match self {
            Self::Ready => "rssTransferReady",
            Self::Duplicate => "rssTransferDuplicate",
            Self::Invalid => "rssTransferInvalid",
            Self::Imported => "rssTransferImported",
        }
    }
}

fn summary(statuses: &[Status], first: Status, tr: &Translator) -> String {
    [first, Status::Duplicate, Status::Invalid]
        .map(|status| {
            let count = statuses.iter().filter(|s| **s == status).count();
            format!("{}: {count}", tr.text(status.key()))
        })
        .join(" · ")
}

fn export_summary(export: &Export, tr: &Translator) -> String {
    format!(
        "{}: {} · {}: {}",
        tr.text("rssTransferCount"),
        export.count,
        tr.text("rssTransferOmitted"),
        export.omitted,
    )
}

// Keep an existing destination intact if writing or flushing the new file fails.
fn save(path: &Path, file: &str) -> std::io::Result<()> {
    let temporary = path.with_file_name(format!(".fluxdown-rss-{}.tmp", std::process::id()));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let written = out.write_all(file.as_bytes()).and_then(|()| out.sync_all());
    drop(out);
    if let Err(error) = written.and_then(|()| fs::rename(&temporary, path)) {
        fs::remove_file(temporary)?;
        return Err(error);
    }
    Ok(())
}

impl RssView {
    pub(super) fn transfer_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("rss-more")
            .ghost()
            .compact()
            .small()
            .icon(Icon::new(FluxIcon::Ellipsis).size(active_theme(cx).extended().icon.md))
            .tooltip(self.t("moreActions", cx))
            .busy(self.transfer_busy)
            .dropdown_menu_with_anchor(Anchor::TopRight, Self::source_menu(None, cx))
            .into_any_element()
    }

    pub(super) fn transfer_menu(
        menu: PopupMenu,
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let this = view.read(cx);
        let disabled = this.controller.stale || this.transfer_busy;
        menu.separator()
            .item(
                PopupMenuItem::new(this.t("rssTransferImport", cx))
                    .disabled(disabled)
                    .on_click(
                        window
                            .listener_for(view, |this, _, window, cx| this.choose_file(window, cx)),
                    ),
            )
            .item(
                PopupMenuItem::new(this.t("rssTransferExport", cx))
                    .disabled(disabled || this.controller.sources.is_empty())
                    .on_click(
                        window
                            .listener_for(view, |this, _, window, cx| this.export_file(window, cx)),
                    ),
            )
    }

    fn run_transfer(
        &mut self,
        task: impl Future<Output = Result<Outcome, &'static str>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transfer_busy = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.transfer_busy = false;
                cx.notify();
                match result {
                    Ok(Outcome::Cancelled) => {}
                    Ok(Outcome::Preview(preview)) => {
                        this.preview_dialog(Arc::new(preview), window, cx)
                    }
                    Ok(Outcome::Export(export)) => this.export_dialog(Arc::new(export), window, cx),
                    Ok(Outcome::Imported(statuses)) => {
                        this.feedback = Some(summary(
                            &statuses,
                            Status::Imported,
                            this.translator.read(cx),
                        ));
                    }
                    Ok(Outcome::Saved(export)) => {
                        let text = export_summary(&export, this.translator.read(cx));
                        window.push_notification(toast::success(text), cx);
                    }
                    Err(key) => window.push_notification(toast::error(this.t(key, cx)), cx),
                }
            }) else {
                // The workspace or window was closed while the operation was in flight.
                return;
            };
        })
        .detach();
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controller.stale || self.transfer_busy {
            return;
        }
        let prompt = self.t("rssTransferImport", cx);
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt),
        });
        let port = self.controller.port.clone();
        let executor = cx.background_executor().clone();
        self.run_transfer(
            async move {
                let Some(paths) = receiver.await.map_err(|_| FAILED)?.map_err(|_| FAILED)? else {
                    return Ok(Outcome::Cancelled);
                };
                let path = paths.into_iter().next().ok_or(FAILED)?;
                let (mut preview, rows) = executor
                    .spawn(async move {
                        if !path.is_file() {
                            return Err(FAILED);
                        }
                        Preview::read(fs::File::open(path).map_err(|_| FAILED)?)
                    })
                    .await?;
                if !rows.is_empty() {
                    let mut params = json!({"action": "preview"});
                    params["sources"] = Value::Array(rows);
                    let reply = port.call(TRANSFER, params).await.map_err(|_| FAILED)?;
                    reconcile(&mut preview.statuses, &reply, false)?;
                }
                Ok(Outcome::Preview(preview))
            },
            window,
            cx,
        );
    }

    fn confirm_import(
        &mut self,
        preview: Arc<Preview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let port = self.controller.port.clone();
        let executor = cx.background_executor().clone();
        self.run_transfer(
            async move {
                let mut statuses = preview.statuses.clone();
                let rows = executor.spawn(async move { preview.confirmed() }).await?;
                let mut params = json!({"action": "import"});
                params["sources"] = Value::Array(rows);
                let reply = port.call(TRANSFER, params).await.map_err(|_| FAILED)?;
                reconcile(&mut statuses, &reply, true)?;
                Ok(Outcome::Imported(statuses))
            },
            window,
            cx,
        );
    }

    fn export_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controller.stale || self.transfer_busy || self.controller.sources.is_empty() {
            return;
        }
        let future = self
            .controller
            .port
            .call(TRANSFER, json!({"action": "export"}));
        let executor = cx.background_executor().clone();
        self.run_transfer(
            async move {
                let reply = future.await.map_err(|_| FAILED)?;
                executor
                    .spawn(async move { Export::parse(reply).map(Outcome::Export) })
                    .await
            },
            window,
            cx,
        );
    }

    fn save_export(&mut self, export: Arc<Export>, window: &mut Window, cx: &mut Context<Self>) {
        let directory = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
        let receiver = cx.prompt_for_new_path(&directory, Some("fluxdown-rss.json"));
        let executor = cx.background_executor().clone();
        self.run_transfer(
            async move {
                let Some(path) = receiver.await.map_err(|_| FAILED)?.map_err(|_| FAILED)? else {
                    return Ok(Outcome::Cancelled);
                };
                executor
                    .spawn(async move {
                        save(&path, &export.file).map_err(|_| FAILED)?;
                        Ok(Outcome::Saved(export))
                    })
                    .await
            },
            window,
            cx,
        );
    }

    fn preview_dialog(&self, preview: Arc<Preview>, window: &mut Window, cx: &mut Context<Self>) {
        let tr = self.translator.clone();
        let ready = preview.statuses.contains(&Status::Ready);
        let title = self.t("rssTransferPreview", cx);
        let cancel = ready.then(|| self.t("cancel", cx));
        let ok = self.t(if ready { "rssTransferConfirm" } else { "close" }, cx);
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            let tr = tr.clone();
            let rows = preview.clone();
            let confirmed = preview.clone();
            dialog
                .title(dialog_title(title.clone(), cx))
                .w(active_theme(cx).text_extent(580.))
                .content(move |content, _, cx| {
                    let body = preview_body(&rows, tr.read(cx), cx);
                    content.min_h_0().child(dialog_scroll_body(
                        "rss-transfer-list",
                        Some(px(420.)),
                        body,
                        cx,
                    ))
                })
                .footer(dialog_footer(
                    cancel.clone(),
                    ok.clone(),
                    DialogIntent::Confirm,
                    cx,
                ))
                .on_ok(move |_, window, cx| {
                    if !ready {
                        return true;
                    }
                    view.update(cx, |this, cx| {
                        if this.controller.stale || this.transfer_busy {
                            window.push_notification(toast::error(this.t(FAILED, cx)), cx);
                            return false;
                        }
                        this.confirm_import(confirmed.clone(), window, cx);
                        true
                    })
                    .unwrap_or(true)
                })
        });
    }

    fn export_dialog(&self, export: Arc<Export>, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.t("rssTransferExport", cx);
        let description = SharedString::from(format!(
            "{}\n{}",
            self.t("rssTransferExportWarning", cx),
            export_summary(&export, self.translator.read(cx))
        ));
        let ready = export.count > 0;
        let cancel = ready.then(|| self.t("cancel", cx));
        let ok = if ready {
            title.clone()
        } else {
            self.t("close", cx)
        };
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            let export = export.clone();
            alert
                .title(dialog_title(title.clone(), cx))
                .description(description.clone())
                .footer(dialog_footer(
                    cancel.clone(),
                    ok.clone(),
                    DialogIntent::Confirm,
                    cx,
                ))
                .on_ok(move |_, window, cx| {
                    if !ready {
                        return true;
                    }
                    view.update(cx, |this, cx| {
                        this.save_export(export.clone(), window, cx);
                        true
                    })
                    .unwrap_or(true)
                })
        });
    }
}

fn preview_body(preview: &Preview, tr: &Translator, cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    v_flex()
        .min_w_0()
        .gap(tokens.spacing.sm)
        .child(tr.text("rssTransferWarning").to_owned())
        .child(summary(&preview.statuses, Status::Ready, tr))
        .children(
            preview
                .statuses
                .iter()
                .zip(&preview.labels)
                .enumerate()
                .map(|(index, (status, label))| {
                    let label = if *status == Status::Invalid {
                        SharedString::default()
                    } else {
                        SharedString::from(label.clone())
                    };
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(tokens.spacing.sm)
                        .child(format!("{}.", index + 1))
                        .child(
                            div()
                                .id(("rss-transfer-source", index))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(label.clone())
                                .tooltip(move |window, cx| tooltip_view(label.clone(), window, cx)),
                        )
                        .child(status_badge(
                            format!("rss-transfer-status-{index}").into(),
                            tr.text(status.key()).to_owned().into(),
                            (*status == Status::Invalid).then_some(tokens.colors.destructive),
                            cx,
                        ))
                }),
        )
}
