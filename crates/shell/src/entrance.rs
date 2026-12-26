//! 主界面入场：各区域自窗口四周依次弹到位；同时记录各区域外框，供首次安装引导收尾时描边。

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use fluxdown_ui_components::spring_settle;
use gpui::{Bounds, Div, ParentElement as _, Pixels, Styled as _, canvas, div, px};

/// 单个区域弹到位的时长，与相邻区域先后开始的间隔。
const SETTLE: Duration = Duration::from_millis(760);
const STAGGER: Duration = Duration::from_millis(55);

/// 主界面的区域，顺序即入场先后。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Region {
    TitleBar,
    Rail,
    Content,
    StatusBar,
}

impl Region {
    const ALL: [Self; 4] = [Self::TitleBar, Self::Rail, Self::Content, Self::StatusBar];

    /// 入场前偏离原位的距离（px）。
    const fn travel(self) -> (f32, f32) {
        match self {
            Self::TitleBar => (0., -42.),
            Self::Rail => (-52., 0.),
            Self::Content => (0., 26.),
            Self::StatusBar => (0., 28.),
        }
    }
}

#[derive(Default)]
pub(crate) struct Entrance {
    since: Option<Instant>,
    /// 布局期写入，因此不放在 entity 里（那会让读它的视图逐帧重建）。
    bounds: [Rc<Cell<Bounds<Pixels>>>; Region::ALL.len()],
}

impl Entrance {
    pub(crate) fn play(&mut self, now: Instant) {
        self.since = Some(now);
    }

    /// 区域外框（窗口坐标）；没有显示时为 `None`。
    pub(crate) fn bounds(&self, region: Region) -> Option<Bounds<Pixels>> {
        let bounds = self.bounds[region as usize].get();
        (!bounds.is_empty()).then_some(bounds)
    }

    /// 本帧的入场姿态；播完后复位。
    pub(crate) fn frame(&mut self, now: Instant) -> Frame<'_> {
        let elapsed = self
            .since
            .map(|since| now.saturating_duration_since(since))
            .filter(|elapsed| *elapsed < SETTLE + STAGGER * (Region::ALL.len() - 1) as u32);
        if elapsed.is_none() {
            self.since = None;
        }
        Frame {
            elapsed,
            bounds: &self.bounds,
        }
    }
}

pub(crate) struct Frame<'a> {
    elapsed: Option<Duration>,
    bounds: &'a [Rc<Cell<Bounds<Pixels>>>; Region::ALL.len()],
}

impl Frame<'_> {
    pub(crate) fn is_moving(&self) -> bool {
        self.elapsed.is_some()
    }

    /// 装一个区域的容器；尺寸与内容由调用方决定。
    pub(crate) fn region(&self, region: Region) -> Div {
        let bounds = self.bounds[region as usize].clone();
        // 先清掉：区域随后若不再显示（如活动栏收起），不会留下旧外框。
        bounds.set(Bounds::default());
        let container = div().relative().child(
            canvas(move |area, _, _| bounds.set(area), |_, (), _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        );
        let Some(elapsed) = self.elapsed else {
            return container;
        };
        let progress = elapsed
            .saturating_sub(STAGGER * region as u32)
            .div_duration_f32(SETTLE);
        let settled = spring_settle(progress.min(1.));
        let (x, y) = region.travel();
        container
            .left(px(x * (1. - settled)))
            .top(px(y * (1. - settled)))
            .opacity(settled.clamp(0., 1.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entrance_ends_and_stops_asking_for_frames() {
        let start = Instant::now();
        let mut entrance = Entrance::default();
        assert!(!entrance.frame(start).is_moving());
        entrance.play(start);
        assert!(entrance.frame(start).is_moving());
        assert!(
            entrance
                .frame(start + Duration::from_millis(900))
                .is_moving()
        );
        assert!(!entrance.frame(start + Duration::from_secs(1)).is_moving());
        assert!(!entrance.frame(start).is_moving());
    }
}
