//! 举报来自社区的文件（Web `CommunityReportDialog.tsx`）。

use fluxdown_protocol::{ApplicationErrorCode, CommunityFileDto, CommunityFilesDto, method};
use fluxdown_ui_components::toast;
use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, button, dialog_title, field_error, field_hint, loading_button,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, App, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement, Render,
    SharedString, Styled, Window,
};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::Button,
    h_flex,
    input::{Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};

use crate::{
    AccountCommand,
    errors::{ErrorContext, error_text},
    host::AccountHost,
    t,
};

const DIALOG_WIDTH: f32 = 440.;
const DETAIL_ROWS: (usize, usize) = (4, 8);
const MAX_DETAIL: usize = 2000;
const MENU_HEIGHT: f32 = 320.;

/// 原因与它的文案键；次序与 Web 一致。
const CATEGORIES: [(&str, &str); 5] = [
    ("malware", "communityReportMalware"),
    ("copyright", "communityReportCopyright"),
    ("illegal", "communityReportIllegal"),
    ("mismatch", "communityReportMismatch"),
    ("other", "communityReportOther"),
];

struct ReportDialog {
    host: Entity<AccountHost>,
    /// `None` = 还没有读到。
    files: Option<Vec<CommunityFileDto>>,
    file: usize,
    category: usize,
    detail: Entity<TextareaState>,
    error: Option<SharedString>,
    busy: bool,
    closed: bool,
}

pub(crate) fn open(host: &Entity<AccountHost>, window: &mut Window, cx: &mut App) {
    let host = host.clone();
    let dialog = cx.new(|cx| {
        let hint = t(
            host.read(cx).translator().read(cx),
            "communityReportDetailHint",
        );
        let detail = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(DETAIL_ROWS.0, DETAIL_ROWS.1)
                .placeholder(hint)
        });
        let mut this = ReportDialog {
            host,
            files: None,
            file: 0,
            category: 0,
            detail,
            error: None,
            busy: false,
            closed: false,
        };
        // 列表属于打开时的账号：换账号或退出后不再显示。
        let user = this.user_id(cx);
        cx.observe_in(
            &this.host.clone(),
            window,
            move |this: &mut ReportDialog, _, window, cx| {
                if this.user_id(cx) != user {
                    this.close(window, cx);
                }
            },
        )
        .detach();
        this.load(cx);
        this
    });
    window.open_dialog(cx, move |builder, _, cx| {
        let state = dialog.read(cx);
        let busy = state.busy;
        let title = state.text("communityReportTitle", cx);
        let content = dialog.clone();
        let closing = dialog.clone();
        builder
            .title(dialog_title(title, cx))
            .w(active_theme(cx).text_extent(DIALOG_WIDTH))
            .close_button(!busy)
            .overlay_closable(!busy)
            .keyboard(!busy)
            // 回车在说明里换行，不提交。
            .on_ok(|_, _, _| false)
            .content(move |body, _, _| body.child(content.clone()))
            .on_close(move |_, _, cx| closing.update(cx, |this, _| this.closed = true))
    });
}

impl ReportDialog {
    fn text(&self, key: &str, cx: &App) -> SharedString {
        t(self.host.read(cx).translator().read(cx), key)
    }

    fn user_id(&self, cx: &App) -> Option<String> {
        let session = self.host.read(cx).controller.session()?;
        Some(session.user.id.clone())
    }

    fn valid_detail(&self, cx: &App) -> Option<String> {
        let detail = self.detail.read(cx).value().trim().to_owned();
        (1..=MAX_DETAIL)
            .contains(&detail.chars().count())
            .then_some(detail)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let future = self
            .host
            .read(cx)
            .port()
            .execute(AccountCommand::Community {
                method: method::AGENT_COMMUNITY_FILES,
                params: serde_json::json!({}),
            });
        cx.spawn(async move |this, cx| {
            let result = future.await.and_then(|value| {
                serde_json::from_value::<CommunityFilesDto>(value).map_err(|error| {
                    log::warn!("community files are malformed: {error:#}");
                    fluxdown_protocol::RpcErrorData::new(ApplicationErrorCode::Internal, false)
                })
            });
            let Ok(()) = this.update(cx, |this, cx| {
                match result {
                    Ok(list) => this.files = Some(list.files),
                    Err(error) => {
                        let translator = this.host.read(cx).translator().read(cx);
                        this.error = Some(error_text(translator, &error, ErrorContext::General));
                    }
                }
                cx.notify();
            }) else {
                // 对话框已释放。
                return;
            };
        })
        .detach();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closed {
            self.closed = true;
            window.close_dialog(cx);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.closed {
            return;
        }
        let Some(detail) = self.valid_detail(cx) else {
            return;
        };
        let file = self.files.as_ref().and_then(|files| files.get(self.file));
        let (Some(file), Some((category, _))) = (file, CATEGORIES.get(self.category)) else {
            return;
        };
        let params = serde_json::json!({
            "mappingId": file.mapping_id, "category": category, "detail": detail,
        });
        self.busy = true;
        self.error = None;
        cx.notify();
        let future = self
            .host
            .read(cx)
            .port()
            .execute(AccountCommand::Community {
                method: method::AGENT_COMMUNITY_REPORT,
                params,
            });
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        let done = this.text("communityReportDone", cx);
                        this.close(window, cx);
                        window.push_notification(toast::success(done), cx);
                    }
                    Err(error) if error.code == ApplicationErrorCode::Conflict => {
                        this.error = Some(this.text("communityReportDuplicate", cx));
                    }
                    Err(error) => {
                        let translator = this.host.read(cx).translator().read(cx);
                        this.error = Some(error_text(translator, &error, ErrorContext::General));
                    }
                }
                cx.notify();
            }) else {
                // 对话框已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    /// 一个下拉：`options` 的下标即取值。
    fn picker(
        &self,
        id: &'static str,
        options: Vec<SharedString>,
        current: usize,
        choose: fn(&mut Self, usize),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let height = active_theme(cx).text_extent(MENU_HEIGHT);
        Button::new(id)
            .outline()
            .control(cx)
            .label(options.get(current).cloned().unwrap_or_default())
            .disabled(self.busy)
            .dropdown_caret(true)
            .w_full()
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let menu = menu.scrollable(true).max_h(height);
                options
                    .iter()
                    .enumerate()
                    .fold(menu, |menu, (index, label)| {
                        let this = this.clone();
                        menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(index == current)
                                .on_click(move |_, _, cx| {
                                    let Ok(()) = this.update(cx, |this, cx| {
                                        choose(this, index);
                                        cx.notify();
                                    }) else {
                                        // 对话框已释放，结束这次选择。
                                        return;
                                    };
                                }),
                        )
                    })
            })
    }
}

impl Render for ReportDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = active_theme(cx).tokens().clone();
        let names: Vec<SharedString> = self
            .files
            .iter()
            .flatten()
            .map(|file| file.file_name.clone().into())
            .collect();
        let ready = !names.is_empty();
        let mut body = v_flex().w_full().gap(tokens.spacing.md);
        if ready {
            let reasons = CATEGORIES.map(|(_, key)| self.text(key, cx)).into();
            let file = self.picker(
                "community-report-file",
                names,
                self.file,
                |this, index| this.file = index,
                cx,
            );
            let category = self.picker(
                "community-report-category",
                reasons,
                self.category,
                |this, index| this.category = index,
                cx,
            );
            let detail = Textarea::new(&self.detail)
                .disabled(self.busy)
                .w_full()
                .text_size(tokens.typography.sm.size)
                .line_height(tokens.typography.sm.line_height);
            let field = |label: SharedString| {
                v_flex()
                    .w_full()
                    .gap(tokens.spacing.xs)
                    .child(field_hint(label, cx))
            };
            body = body
                .child(field(self.text("communityReportFile", cx)).child(file))
                .child(field(self.text("communityReportCategory", cx)).child(category))
                .child(field(self.text("communityReportDetail", cx)).child(detail));
        } else if self.error.is_none() {
            let key = if self.files.is_some() {
                "communityReportEmpty"
            } else {
                "communityLoading"
            };
            body = body.child(field_hint(self.text(key, cx), cx));
        }
        body.children(self.error.clone().map(|error| field_error(error, cx)))
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap(tokens.spacing.sm)
                    .child(
                        button(
                            "community-report-cancel",
                            self.text("cancel", cx),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.close(window, cx)),
                        ),
                    )
                    .child(
                        loading_button(
                            "community-report-ok",
                            self.text("communityReportSubmit", cx),
                            ButtonVariant::Primary,
                            self.busy,
                            cx,
                        )
                        .disabled(!ready || self.busy || self.valid_detail(cx).is_none())
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)),
                        ),
                    ),
            )
    }
}
