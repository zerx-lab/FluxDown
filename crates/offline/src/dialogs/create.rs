//! 新建对话框：多行来源输入、种子文件标签、无法识别的行提示、开始按钮。
//!
//! 输入、种子、进行中状态都在 [`OfflineView`] 里（提交与结果处理见 `actions.rs`），
//! 对话框只是它们的一个视图：关闭对话框不丢草稿，提交全部成功后由页面关闭并清空。

use fluxdown_ui_components::{BusyExt as _, ControlExt as _, FluxIcon, field_error, tooltip_view};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{
    Disableable as _, Icon, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Textarea,
    v_flex,
};

use crate::{
    model::{
        source::InvalidReason,
        text::{ellipsize_name, sanitize},
    },
    strings,
    view::OfflineView,
};

/// 对话框宽度（随文字缩放）。
const DIALOG_WIDTH: f32 = 560.;
/// 输入框默认显示的行数。
const INPUT_LINES: f32 = 6.;
/// 最多逐条列出的无法识别的行数，其余折成「另有 n 行」。
const MAX_INVALID_SHOWN: usize = 3;
/// 无法识别的行在提示里最多显示的列数。
const INVALID_TEXT_WIDTH: usize = 48;
/// 种子标签的最大宽度（随文字缩放）。
const TORRENT_CHIP_MAX_WIDTH: f32 = 280.;

pub(crate) struct CreateDialog {
    view: Entity<OfflineView>,
    focused: bool,
}

/// 打开新建对话框（已开着时不重复打开）。
pub(crate) fn open(view: &mut OfflineView, window: &mut Window, cx: &mut Context<OfflineView>) {
    if view
        .create_dialog
        .as_ref()
        .is_some_and(|dialog| dialog.upgrade().is_some())
    {
        return;
    }
    let owner = cx.entity();
    let dialog = cx.new(|cx| {
        cx.observe(&owner, |_, _, cx| cx.notify()).detach();
        CreateDialog {
            view: owner.clone(),
            focused: false,
        }
    });
    view.create_dialog = Some(dialog.downgrade());
    let title = view.t(strings::CREATE_TITLE, cx);
    window.open_dialog(cx, move |frame, _, cx| {
        let dialog = dialog.clone();
        frame
            .title(fluxdown_ui_components::dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(DIALOG_WIDTH))
            .content(move |content, _, _| content.min_h_0().child(dialog.clone()))
    });
    view.track_dialog(window, cx);
}

impl CreateDialog {
    fn render_torrent_chip(
        &self,
        index: usize,
        name: String,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let name = SharedString::from(sanitize(&name));
        let remove_label = self.view.read(cx).t(strings::TORRENT_REMOVE, cx);
        let hover = ext.colors.row_hover;
        h_flex()
            .max_w(theme.text_extent(TORRENT_CHIP_MAX_WIDTH))
            .h(theme.density().control)
            .items_center()
            .gap(tokens.spacing.xs)
            .pl(tokens.spacing.sm)
            .pr(tokens.spacing.xxs)
            .rounded(tokens.radius.md)
            .border(ext.stroke.thin)
            .border_color(ext.colors.hairline)
            .bg(tokens.colors.muted)
            .child(
                Icon::new(FluxIcon::FileArchive)
                    .size(ext.icon.md)
                    .text_color(tokens.colors.muted_foreground),
            )
            .child(
                div()
                    .id(("offline-torrent-name", index))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(tokens.typography.xs.size)
                    .line_height(tokens.typography.xs.line_height)
                    .text_color(tokens.colors.foreground)
                    .tooltip({
                        let full = name.clone();
                        move |window, cx| tooltip_view(full.clone(), window, cx)
                    })
                    .child(name),
            )
            .child(
                div()
                    .id(("offline-torrent-remove", index))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(theme.density().control - tokens.spacing.xs)
                    .rounded(tokens.radius.sm)
                    .cursor_pointer()
                    .text_color(tokens.colors.muted_foreground)
                    .hover(move |style| style.bg(hover))
                    .tooltip(move |window, cx| tooltip_view(remove_label.clone(), window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.view
                            .update(cx, |view, cx| view.remove_torrent(index, cx));
                    }))
                    .child(Icon::new(FluxIcon::X).size(ext.icon.sm)),
            )
            .into_any_element()
    }
}

impl Render for CreateDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused {
            self.focused = true;
            let input = self.view.read(cx).input.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.view
            .update(cx, |view, cx| view.sync_placeholder(window, cx));
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let xs = tokens.typography.xs;
        let sm = tokens.typography.sm;
        let view = self.view.read(cx);
        let height = sm.line_height * INPUT_LINES + tokens.spacing.xs * 2.;
        let editor = Textarea::new(&view.input)
            .h(height)
            .w_full()
            .text_size(sm.size)
            .line_height(sm.line_height);
        let shown_invalid = if view.show_invalid {
            view.analysis.invalid.as_slice()
        } else {
            &[]
        };
        let invalid_lines: Vec<SharedString> = shown_invalid
            .iter()
            .take(MAX_INVALID_SHOWN)
            .map(|line| {
                let text = ellipsize_name(&sanitize(&line.text), INVALID_TEXT_WIDTH);
                let key = match line.reason {
                    InvalidReason::Unrecognized => strings::INVALID_LINE,
                    InvalidReason::Segmented => strings::INVALID_SEGMENTED,
                };
                view.with(
                    key,
                    &[("line", &line.line.to_string()), ("text", &text)],
                    cx,
                )
            })
            .collect();
        let hidden_invalid = shown_invalid.len().saturating_sub(MAX_INVALID_SHOWN);
        let hint = view.with(
            strings::INPUT_HINT,
            &[("shortcut", strings::SUBMIT_SHORTCUT)],
            cx,
        );
        let invalid_more = (hidden_invalid > 0).then(|| {
            view.with(
                strings::INVALID_MORE,
                &[("n", &hidden_invalid.to_string())],
                cx,
            )
        });
        let notice = view.torrent_notice.clone();
        let names: Vec<String> = view.torrents.iter().map(|file| file.name.clone()).collect();
        let creating = view.creating;
        let picking = view.picking_torrent;
        let can_submit = view.can_submit();
        let pick_label = view.t(strings::PICK_TORRENT, cx);
        let cancel_label = view.t(strings::CANCEL, cx);
        let start_label = view.t(strings::START, cx);
        let chips: Vec<gpui::AnyElement> = names
            .into_iter()
            .enumerate()
            .map(|(index, name)| self.render_torrent_chip(index, name, cx))
            .collect();
        v_flex()
            .w_full()
            .min_w_0()
            .gap(tokens.spacing.sm)
            .child(editor)
            .when(!invalid_lines.is_empty(), |column| {
                column.child(
                    v_flex()
                        .w_full()
                        .gap(tokens.spacing.xxs)
                        .children(
                            invalid_lines
                                .into_iter()
                                .map(|line| field_error(line, cx).min_w_0().truncate()),
                        )
                        .when_some(invalid_more, |list, more| list.child(field_error(more, cx))),
                )
            })
            .when(!chips.is_empty(), |column| {
                column.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap(tokens.spacing.xs)
                        .children(chips),
                )
            })
            .when_some(notice, |column, notice| {
                column.child(field_error(notice, cx))
            })
            .child(
                div()
                    .text_size(xs.size)
                    .line_height(xs.line_height)
                    .text_color(ext.colors.text_tertiary)
                    .child(hint),
            )
            .child(
                h_flex()
                    .w_full()
                    .pt(tokens.spacing.xs)
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .child(
                        Button::new("offline-pick-torrent")
                            .outline()
                            .icon(Icon::new(FluxIcon::FileArchive).size(ext.icon.md))
                            .label(pick_label)
                            .control(cx)
                            .busy(picking)
                            .disabled(creating)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.view
                                    .update(cx, |view, cx| view.pick_torrent(window, cx));
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("offline-create-cancel")
                            .outline()
                            .label(cancel_label)
                            .control(cx)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("offline-start")
                            .primary()
                            .label(start_label)
                            .control(cx)
                            .busy(creating)
                            .disabled(!creating && !can_submit)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.view.update(cx, |view, cx| view.submit(window, cx));
                            })),
                    ),
            )
    }
}
