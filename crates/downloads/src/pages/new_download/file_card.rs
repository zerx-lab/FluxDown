//! 单条链接的文件卡片：文件图标 + 可编辑文件名 + 大小 / 探测状态，取代独立的「重命名」字段与
//! 链接框下方的探测提示行。批量或尚无链接时不显示（批量的重复提示留在链接框下方）。

use fluxdown_ui_components::{ControlExt as _, card, field_hint};
use fluxdown_ui_icon_pack::FileKind;
use fluxdown_ui_theme::active_theme;
use gpui::{
    Context, Div, ParentElement, SharedString, Styled, Window, prelude::FluentBuilder as _,
};
use gpui_component::{Sizable as _, h_flex, input::Input, spinner::Spinner, v_flex};

use super::NewDownloadView;
use crate::{components::file_icon::name_file_icon, model::file_extension};

impl NewDownloadView {
    pub(super) fn render_file_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        // 图标跟随当前显示的文件名：手填名 › 探测 / `out=` 名 › 链接路径（去掉查询串）。
        let typed = self.rename.read(cx).value();
        let detected = self.probe.file_name(&self.entries);
        let url_path = entry.url.split(['?', '#']).next().unwrap_or_default();
        let icon_name = [typed.trim(), detected]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or(url_path)
            .to_owned();
        let (caption, busy) = self
            .probe_caption()
            .unwrap_or_else(|| (SharedString::from(entry.url.clone()), false));
        let icon = name_file_icon(
            &icon_name.to_lowercase(),
            FileKind::of_name(&icon_name),
            &file_extension(&icon_name),
            extended.icon.lg * 2.,
            window,
            cx,
        );
        let duplicate = self.render_duplicate_hint(cx);
        Some(
            card(cx).bg(extended.colors.chrome).child(
                h_flex()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .p(tokens.spacing.sm + tokens.spacing.xxs)
                    .pl(tokens.spacing.md)
                    .child(icon)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(tokens.spacing.xs)
                            .child(Input::new(&self.rename).control(cx).w_full().min_w_0())
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(tokens.spacing.xs)
                                    .when(busy, |row| row.child(Spinner::new().xsmall()))
                                    .child(
                                        field_hint(caption, cx)
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis_middle(),
                                    ),
                            )
                            .children(duplicate)
                            .children(self.render_duplicate_warning(cx))
                            .children(self.render_capture_name_candidates(cx)),
                    ),
            ),
        )
    }
}
