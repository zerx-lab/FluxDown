//! 停靠详情面板的开合动效：面板从停靠边滑入 / 滑出，主内容同步让位。
//!
//! 做法是把整个分栏容器向停靠边外撑大「尚未露出的面板尺寸」并裁剪，而不是动画期间换一套布局：
//! 面板始终以完整尺寸排版（内容不会被压窄重排），元素路径不变，滚动位置与内部动画状态不会在
//! 开合首尾被重置。

use super::*;
use gpui::Pixels;
use gpui_base::{Transition, TransitionState};
use gpui_component::ActiveTheme as _;

/// 主内容在分栏里的最小尺寸（与 gpui-base 分栏面板的默认下限一致）。
const CONTENT_MIN_SIZE: Pixels = px(100.);

/// 详情面板开合的动画状态。
#[derive(Default)]
pub(super) struct DetailSlide {
    reveal: TransitionState<f32>,
    /// 上一帧面板藏在停靠边外的尺寸。
    hidden: Pixels,
    /// 完全收起后释放面板绑定的任务：立即释放会让滑出中的面板变空。
    release_when_closed: bool,
}

impl DetailSlide {
    /// 下一帧直接落到目标状态，不播放动画（载入持久化偏好时）。
    pub(super) fn snap(&mut self) {
        self.reveal = TransitionState::default();
    }

    pub(super) fn release_when_closed(&mut self) {
        self.release_when_closed = true;
    }
}

impl DownloadView {
    /// 主内容与停靠详情面板的分栏；面板完全收起时只有主内容。
    pub(super) fn render_detail_split(
        &mut self,
        content: gpui::AnyElement,
        prefs: &ViewPrefs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let open = prefs.detail_open;
        let motion = cx.theme().motion_tokens();
        let policy = Transition::new(motion.duration_normal).easing(motion.easing_move.clone());
        let target = if open { 1. } else { 0. };
        let amount = self
            .detail_slide
            .reveal
            .sample(target, policy, window, cx)
            .value;

        if open {
            self.detail_slide.release_when_closed = false;
        } else if amount <= f32::EPSILON {
            self.detail_slide.hidden = px(0.);
            if std::mem::take(&mut self.detail_slide.release_when_closed) {
                self.detail = None;
                self.detail_group = None;
            }
            return content;
        }

        let range = match prefs.detail_placement {
            DetailPlacement::Bottom => px(160.)..px(480.),
            DetailPlacement::Right => px(220.)..px(560.),
        };
        let split = self.detail_resizable_state.read(cx);
        let size = split
            .sizes()
            .get(1)
            .copied()
            .unwrap_or(px(prefs.detail_size))
            .clamp(range.start, range.end);
        let hidden = size * (1. - amount).max(0.);
        let last_hidden = std::mem::replace(&mut self.detail_slide.hidden, hidden);
        // 容器尺寸随动画变化时面板须保持原尺寸，否则分栏会按比例缩放它；落定的那一帧容器仍在
        // 变化，同样固定。窗口已放不下原尺寸时例外，交回分栏按比例收缩。平时不固定：窗口缩放时
        // 两侧仍按比例分配。
        let keep_size = hidden > px(0.)
            || (last_hidden > px(0.)
                && size + CONTENT_MIN_SIZE <= split.container_size() - last_hidden);

        let on_resize = cx.listener(|this, state: &Entity<ResizableState>, _, cx| {
            if let Some(size) = state.read(cx).sizes().get(1).copied() {
                let size = f32::from(size);
                if size > 0. {
                    this.mutate_prefs(|prefs| prefs.detail_size = size, cx);
                }
            }
        });
        let group = match prefs.detail_placement {
            DetailPlacement::Bottom => v_resizable("downloads-detail-split"),
            DetailPlacement::Right => h_resizable("downloads-detail-split"),
        };
        let panel = resizable_panel()
            .size(px(prefs.detail_size))
            .flex_none()
            .size_range(range)
            .child(self.render_detail_panel(cx));
        let group = group
            .with_state(&self.detail_resizable_state)
            .on_resize(on_resize)
            .child(resizable_panel().child(content))
            .child(if keep_size { panel.fixed() } else { panel });

        let canvas = div().absolute().top_0().left_0();
        let canvas = match prefs.detail_placement {
            DetailPlacement::Bottom => canvas.right_0().bottom(-hidden),
            DetailPlacement::Right => canvas.right(-hidden).bottom_0(),
        };
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(canvas.child(group))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DownloadsResult, PortFuture};
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{TestAppContext, VisualTestContext};

    struct LocalPort;
    impl DownloadsPort for LocalPort {
        fn execute(&self, _: DownloadsCommand) -> PortFuture<DownloadsResult> {
            Box::pin(async { Ok(DownloadsResult::Unit) })
        }
    }

    fn open_view(
        cx: &mut TestAppContext,
        prefs: serde_json::Value,
        reduce_motion: bool,
    ) -> (Entity<DownloadView>, &mut VisualTestContext) {
        let catalog = I18nCatalog::load_embedded().expect("i18n");
        let task = serde_json::from_value(serde_json::json!({
            "taskId":"task", "url":"https://example.invalid/file", "fileName":"file",
            "saveDir":"/tmp", "status":3, "downloadedBytes":1, "totalBytes":1,
            "errorMessage":"", "createdAt":"1", "proxyUrl":"", "queueId":"main", "checksum":""
        }))
        .expect("task fixture");
        let mut snapshot = fluxdown_protocol::AgentSnapshot {
            daemon_connected: true,
            ..Default::default()
        };
        snapshot.daemon.tasks = vec![task];
        snapshot
            .preferences
            .values
            .insert(VIEW_PREFS_KEY.into(), prefs);
        cx.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            cx.set_reduce_motion(reduce_motion);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let translator = cx.new(|_| catalog.translator("en"));
            DownloadView::new(translator, Arc::new(LocalPort), window, cx)
        });
        draw(&view, cx);
        view.update(cx, |view, cx| view.replace_snapshot(&snapshot, cx));
        draw(&view, cx);
        (view, cx)
    }

    fn draw(view: &Entity<DownloadView>, cx: &mut VisualTestContext) {
        view.update(cx, |_, cx| cx.notify());
        cx.refresh().expect("draw");
        cx.run_until_parked();
    }

    fn advance(view: &Entity<DownloadView>, cx: &mut VisualTestContext, millis: u64) {
        cx.executor().advance_clock(Duration::from_millis(millis));
        draw(view, cx);
    }

    fn open_task(view: &Entity<DownloadView>, cx: &mut VisualTestContext) {
        view.update_in(cx, |view, window, cx| {
            view.open_detail_for(RowKey::Local("task".into()), window, cx);
        });
        draw(view, cx);
    }

    fn hidden(view: &Entity<DownloadView>, cx: &mut VisualTestContext) -> Pixels {
        view.read_with(cx, |view, _| view.detail_slide.hidden)
    }

    fn panel_size(view: &Entity<DownloadView>, cx: &mut VisualTestContext) -> Pixels {
        view.read_with(cx, |view, cx| {
            view.detail_resizable_state.read(cx).sizes()[1]
        })
    }

    #[gpui::test]
    fn slides_at_full_size_and_keeps_task_until_closed(cx: &mut TestAppContext) {
        for (placement, size) in [("right", 260.), ("bottom", 200.)] {
            let prefs = serde_json::json!({"detail_placement": placement, "detail_size": size});
            let (view, cx) = open_view(cx, prefs, false);
            for _ in 0..2 {
                open_task(&view, cx);
                assert_eq!(hidden(&view, cx), px(size), "{placement}");
                advance(&view, cx, 60);
                let partly = hidden(&view, cx);
                assert!(partly > px(0.) && partly < px(size), "{placement}");
                advance(&view, cx, 1000);
                draw(&view, cx);
                assert_eq!(hidden(&view, cx), px(0.));
                assert!((panel_size(&view, cx) - px(size)).abs() < px(0.5));

                view.update(cx, |view, cx| view.on_close_detail_panel(cx));
                draw(&view, cx);
                advance(&view, cx, 60);
                assert!(hidden(&view, cx) > px(0.));
                assert!(view.read_with(cx, |view, _| view.detail.is_some()));
                advance(&view, cx, 1000);
                assert!(view.read_with(cx, |view, _| view.detail.is_none()));
            }
        }
    }

    #[gpui::test]
    fn reopening_midway_continues_from_current_frame(cx: &mut TestAppContext) {
        let (view, cx) = open_view(cx, serde_json::json!({}), false);
        open_task(&view, cx);
        advance(&view, cx, 1000);
        view.update(cx, |view, cx| view.on_close_detail_panel(cx));
        draw(&view, cx);
        advance(&view, cx, 80);
        let midway = hidden(&view, cx);
        assert!(midway > px(0.));
        open_task(&view, cx);
        assert!((hidden(&view, cx) - midway).abs() < px(0.5));
        advance(&view, cx, 1000);
        assert_eq!(hidden(&view, cx), px(0.));
        assert!(view.read_with(cx, |view, _| view.detail.is_some()));
    }

    #[gpui::test]
    fn restored_preference_and_reduced_motion_skip_the_slide(cx: &mut TestAppContext) {
        let (view, cx1) = open_view(cx, serde_json::json!({"detail_open": true}), false);
        assert_eq!(hidden(&view, cx1), px(0.));
        assert!(panel_size(&view, cx1) > px(0.));

        let (view, cx) = open_view(cx, serde_json::json!({}), true);
        open_task(&view, cx);
        assert_eq!(hidden(&view, cx), px(0.));
        view.update(cx, |view, cx| view.on_close_detail_panel(cx));
        draw(&view, cx);
        assert!(view.read_with(cx, |view, _| view.detail.is_none()));
    }
}
