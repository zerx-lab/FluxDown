//! 独立窗口高度贴合表单内容：表单自然高度变化（贴入链接出现文件卡片、展开高级选项、
//! 批量提示…）时，把窗口内容区高度调为「视口 − 滚动区 + 表单」，避免大段留白；上限为
//! 屏幕可用区（去掉菜单栏 / 任务栏）内窗口顶边以下的空间（窗口改高时顶边不动、向下生长），
//! 且不超过可用区高度的 [`MAX_SCREEN_FRACTION`]，超出才在表单区滚动。
//!
//! 屏幕可用区与窗口坐标在部分 Linux 桌面（Wayland 不报全局坐标、面板不计入工作区等）
//! 可能不准或缺失，故另有固定硬上限 [`MAX_CONTENT_HEIGHT`]：无论动态计算结果如何，自动
//! 贴合都不会超过它（取 768 高屏幕扣掉面板 / 任务栏后仍放得下的值）。
//!
//! 只在表单高度变化时调整：用户手动拖动窗口后，内容不变就不改回；最大化 / 全屏不动。
//! 两个探针都是无命中区域的 `canvas`，在 prepaint 记录尺寸，真正改窗口经 `Window::defer`
//! 推到本帧之后。

use std::cell::Cell;

use gpui::{AnyElement, App, IntoElement, Pixels, Styled, Window, canvas, size};

/// 自动贴合时窗口内容区最多占屏幕高度的比例。
const MAX_SCREEN_FRACTION: f32 = 0.9;
/// 自动贴合的固定硬上限（内容区逻辑像素），不依赖屏幕信息。
const MAX_CONTENT_HEIGHT: f32 = 640.;
/// 小于该差值（逻辑像素）视为未变化，避免亚像素抖动反复改窗口。
const EPSILON: f32 = 0.5;
/// 窗口底边与屏幕可用区底边至少留出的距离。
const SCREEN_MARGIN: f32 = 16.;

#[derive(Default)]
pub(super) struct HeightFit {
    /// 表单滚动区（视口内 `flex_1` 槽位）当前高度。
    scroll: Cell<Pixels>,
    /// 上次已据以调整窗口的表单自然高度；初值 0 让首帧必定贴合一次。
    form: Cell<Pixels>,
}

impl HeightFit {
    /// 放进滚动区槽位（`relative`）内，记录槽位高度；须排在表单探针之前绘制。
    pub(super) fn scroll_probe(self: &std::rc::Rc<Self>) -> AnyElement {
        let fit = self.clone();
        canvas(
            move |rect, _, _| fit.scroll.set(rect.size.height),
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// 放进表单根（`relative`）内，按表单自然高度贴合窗口。
    pub(super) fn form_probe(self: &std::rc::Rc<Self>) -> AnyElement {
        let fit = self.clone();
        canvas(
            move |rect, window, cx| fit.observe(rect.size.height, window, cx),
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    fn observe(&self, form: Pixels, window: &mut Window, cx: &mut App) {
        if (f32::from(form) - f32::from(self.form.get())).abs() < EPSILON {
            return;
        }
        self.form.set(form);
        if window.is_maximized() || window.is_fullscreen() {
            return;
        }
        let viewport = window.viewport_size();
        let mut height =
            (viewport.height - self.scroll.get() + form).min(Pixels::from(MAX_CONTENT_HEIGHT));
        if let Some(display) = window.display(cx) {
            let screen = display.visible_bounds();
            let outer = window.bounds();
            // 窗口外框比内容区多出的部分（系统标题栏 / 边框；透明标题栏时为 0）。
            let chrome = (outer.size.height - viewport.height).max(Pixels::ZERO);
            let below_top = screen.bottom() - outer.top() - Pixels::from(SCREEN_MARGIN);
            let cap = (screen.size.height * MAX_SCREEN_FRACTION).min(below_top) - chrome;
            if height > cap {
                height = cap;
            }
        }
        if (f32::from(height) - f32::from(viewport.height)).abs() < EPSILON {
            return;
        }
        window.defer(cx, move |window, _| {
            let width = window.viewport_size().width;
            window.resize(size(width, height));
        });
    }
}
