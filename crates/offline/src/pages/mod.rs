//! 离线下载页绘制:紧凑页头(含额度指示)、任务工具栏、列表 / 网格与各种状态卡。
//!
//! 页面无侧栏,内容区居中限宽、整体纵向滚动。状态切换(加载 / 未登录 / 未开通 / 就绪)只替换
//! 页头以下的内容,页头与滚动容器保持不变;刷新、轮询与本地重绘不动列表结构,只改行内容。
//! 新建任务在对话框里(`dialogs/create.rs`),页面只放入口按钮。

mod gate;
mod grid;
mod header;
mod row;
mod tasks;

use fluxdown_protocol::OfflineSourceKind;
use fluxdown_ui_components::FluxIcon;
use fluxdown_ui_theme::{ExtendedColors, Pane, active_theme};
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{h_flex, scroll::ScrollableElement as _, v_flex};

use crate::{
    model::phase::PhaseTone,
    strings,
    view::{Gate, OfflineView},
};

/// 内容区最大宽度(随文字缩放)。
const CONTENT_MAX_WIDTH: f32 = 1120.;

/// 阶段颜色语义:完成绿、进行中蓝、失败红、排队 / 等待黄,取消用暂停色。
/// 下载页的「已完成」是中性灰,离线页要一眼区分终态,所以完成与排队改用语义色。
pub(super) fn tone_color(tone: PhaseTone, colors: &ExtendedColors) -> Hsla {
    match tone {
        PhaseTone::Queued => colors.warning,
        PhaseTone::Active => colors.status_downloading,
        PhaseTone::Done => colors.success,
        PhaseTone::Failed => colors.status_failed,
        PhaseTone::Stopped => colors.status_paused,
    }
}

pub(super) fn source_icon(kind: OfflineSourceKind) -> FluxIcon {
    match kind {
        OfflineSourceKind::Http => FluxIcon::Link,
        OfflineSourceKind::Magnet => FluxIcon::Magnet,
        OfflineSourceKind::Torrent => FluxIcon::FileArchive,
        OfflineSourceKind::Unknown => FluxIcon::File,
    }
}

pub(super) const fn source_label_key(kind: OfflineSourceKind) -> &'static str {
    match kind {
        OfflineSourceKind::Http | OfflineSourceKind::Unknown => strings::SOURCE_HTTP,
        OfflineSourceKind::Magnet => strings::SOURCE_MAGNET,
        OfflineSourceKind::Torrent => strings::SOURCE_TORRENT,
    }
}

impl Render for OfflineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: Vec<AnyElement> = match self.gate {
            Gate::Loading => self.render_loading(cx),
            Gate::SignedOut => vec![self.render_signed_out(cx)],
            Gate::Disabled => vec![self.render_disabled(cx)],
            Gate::Failed(key) => vec![self.render_failed(key, cx)],
            Gate::Ready => self.render_ready(window, cx),
        };
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let content = v_flex()
            .flex_none()
            .w_full()
            .max_w(theme.text_extent(CONTENT_MAX_WIDTH))
            .px(tokens.spacing.xl)
            .py(tokens.spacing.lg)
            .gap(tokens.spacing.lg)
            .child(self.render_heading(cx))
            .children(body);
        v_flex()
            .key_context(crate::commands::KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_clear_selection))
            .on_action(cx.listener(Self::on_delete_selected))
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme.pane(Pane::Surface))
            .when(self.stale, |page| page.child(self.render_stale_notice(cx)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        h_flex()
                            .id("offline-scroll")
                            .size_full()
                            .items_start()
                            .justify_center()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(content),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
