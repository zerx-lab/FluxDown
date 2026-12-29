//! 引导动画的时间与缓动。
//!
//! 时间一律取执行器时钟（[`now`]），测试可以推进它；系统「减弱动态效果」时各处直接落到终态。

use std::time::{Duration, Instant};

use gpui::App;
use gpui_base::Easing;

pub(crate) use fluxdown_ui_components::spring_settle as spring;

/// 主缓动：选项铺色、开关、背景跟手等。
pub(crate) const EASE: Easing = bezier(0.2, 0.8, 0.2, 1.);
/// 面板从按钮处圆形展开。
pub(crate) const UNFOLD: Easing = bezier(0.3, 0.7, 0.2, 1.);
/// 先慢后快：被吸走、淡出。
pub(crate) const ACCELERATE: Easing = bezier(0.42, 0., 1., 1.);
/// 先快后慢：淡入、收尾。
pub(crate) const DECELERATE: Easing = bezier(0., 0., 0.58, 1.);
/// 磁力链接被吸进磁铁：起步迟疑，末段猛冲。
pub(crate) const SUCK: Easing = bezier(0.6, 0., 0.9, 0.5);

const fn bezier(x1: f32, y1: f32, x2: f32, y2: f32) -> Easing {
    Easing::CubicBezier { x1, y1, x2, y2 }
}

pub(crate) fn now(cx: &App) -> Instant {
    cx.background_executor().now()
}

/// 距开始 `elapsed`，延后 `delay` 毫秒、历时 `length` 毫秒的动画的线性进度（0..=1）。
pub(crate) fn progress(elapsed: Duration, delay: u64, length: u64) -> f32 {
    let elapsed = elapsed.saturating_sub(Duration::from_millis(delay));
    (elapsed.as_secs_f32() * 1000. / length as f32).min(1.)
}

/// 逐帧模拟的步长：首帧或停顿后恢复取一帧，长卡顿截断，避免弹簧发散。
pub(crate) fn frame_step(last: Option<Instant>, now: Instant) -> f32 {
    last.map_or(1. / 60., |last| {
        now.saturating_duration_since(last)
            .as_secs_f32()
            .clamp(0.001, 0.033)
    })
}

pub(crate) fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_waits_for_the_delay_and_stops_at_one() {
        let at = |ms| progress(Duration::from_millis(ms), 100, 200);
        assert_eq!(at(0), 0.);
        assert_eq!(at(100), 0.);
        assert!((at(200) - 0.5).abs() < 1e-3);
        assert_eq!(at(900), 1.);
    }
}
