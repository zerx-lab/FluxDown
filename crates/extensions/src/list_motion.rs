//! 列表增减动画：渲染期对比上次见到的键，记录新增 / 移除的行；行高由
//! `fluxdown_ui_components::Reveal` 按进度展开或收起。移除的行保留一份快照播完收起动画。
//! 只在动画期间逐帧请求重建所在视图。

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use fluxdown_ui_components::Reveal;
use gpui::{AnyElement, App, IntoElement as _, SharedString, Window};
use gpui_component::ActiveTheme as _;

/// 列表增减动画时长：系统「减弱动态效果」时为 0（直接落终态）。
fn motion_duration(cx: &App) -> Duration {
    if cx.reduce_motion() {
        Duration::ZERO
    } else {
        cx.theme().motion_tokens().duration_normal
    }
}

/// 已从数据里移除、仍在收起的行。
pub(crate) struct Departed<T> {
    /// 移除前所在位置。
    pub index: usize,
    pub item: T,
    key: String,
    at: Instant,
}

pub(crate) struct ListMotion<T> {
    /// 上次见到的（键，快照）；键序列变化时才重新复制。
    known: Vec<(String, T)>,
    primed: bool,
    arrived: HashMap<String, Instant>,
    departed: Vec<Departed<T>>,
}

impl<T> Default for ListMotion<T> {
    fn default() -> Self {
        Self {
            known: Vec::new(),
            primed: false,
            arrived: HashMap::new(),
            departed: Vec::new(),
        }
    }
}

impl<T> ListMotion<T> {
    /// 渲染期在 [`Self::sync`] 之后调用：清掉播完的记录，仍有行在动时请求下一帧。
    pub fn tick(&mut self, now: Instant, window: &mut Window, cx: &App) {
        if self.prune(now, motion_duration(cx)) {
            window.request_animation_frame();
        }
    }

    /// 现存行按展开进度包裹，收起中的行（`ghost` 渲染，不可交互）插回原位置。
    pub fn compose(
        &self,
        live: impl IntoIterator<Item = (SharedString, AnyElement)>,
        ghost: impl Fn(&T) -> AnyElement,
        now: Instant,
        cx: &App,
    ) -> Vec<AnyElement> {
        let duration = motion_duration(cx);
        let easing = cx.theme().motion_tokens().easing_move.clone();
        let wrap = |key: &str, progress: f32, child: AnyElement| {
            Reveal::new(
                SharedString::from(format!("row:{key}")),
                easing.sample(progress),
                child,
            )
            .into_any_element()
        };
        let mut rows = live
            .into_iter()
            .map(|(key, row)| wrap(&key, self.entering(&key, now, duration), row))
            .collect::<Vec<_>>();
        for (gone, remaining) in self.departing(now, duration) {
            let row = wrap(&gone.key, remaining, ghost(&gone.item));
            rows.insert(gone.index.min(rows.len()), row);
        }
        rows
    }

    /// 渲染期调用：与上次的键对比。首次只记录现状，不播放任何动画。
    pub fn sync<I>(
        &mut self,
        items: &[I],
        key: impl Fn(&I) -> &str,
        snapshot: impl Fn(&I) -> T,
        now: Instant,
    ) {
        let unchanged = items.len() == self.known.len()
            && items
                .iter()
                .zip(&self.known)
                .all(|(item, (known, _))| key(item) == known);
        if self.primed && unchanged {
            return;
        }
        let previous = std::mem::take(&mut self.known);
        self.known = items
            .iter()
            .map(|item| (key(item).to_owned(), snapshot(item)))
            .collect();
        if !std::mem::replace(&mut self.primed, true) {
            return;
        }
        for (name, _) in &self.known {
            if !previous.iter().any(|(old, _)| old == name) {
                self.departed.retain(|gone| &gone.key != name);
                self.arrived.insert(name.clone(), now);
            }
        }
        for (index, (name, item)) in previous.into_iter().enumerate() {
            if !self.known.iter().any(|(current, _)| *current == name) {
                self.arrived.remove(&name);
                self.departed.push(Departed {
                    index,
                    item,
                    key: name,
                    at: now,
                });
            }
        }
    }

    /// 丢弃播完的记录；返回是否还有行在动（调用方据此请求下一帧）。
    pub fn prune(&mut self, now: Instant, duration: Duration) -> bool {
        self.arrived
            .retain(|_, at| now.saturating_duration_since(*at) < duration);
        self.departed
            .retain(|gone| now.saturating_duration_since(gone.at) < duration);
        !self.arrived.is_empty() || !self.departed.is_empty()
    }

    /// 现存行的展开进度（`0..=1`，线性）。
    pub fn entering(&self, key: &str, now: Instant, duration: Duration) -> f32 {
        self.arrived
            .get(key)
            .map_or(1., |at| fraction(*at, now, duration))
    }

    /// 收起中的行与其剩余高度比例（`1..=0`，线性），按原位置升序。
    pub fn departing(
        &self,
        now: Instant,
        duration: Duration,
    ) -> impl Iterator<Item = (&Departed<T>, f32)> {
        self.departed
            .iter()
            .map(move |gone| (gone, 1. - fraction(gone.at, now, duration)))
    }
}

fn fraction(since: Instant, now: Instant, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.;
    }
    (now.saturating_duration_since(since).as_secs_f32() / duration.as_secs_f32()).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::ListMotion;

    const FRAME: Duration = Duration::from_millis(100);

    fn sync(motion: &mut ListMotion<String>, items: &[&str], now: Instant) {
        motion.sync(items, |item| item, |item| (*item).to_owned(), now);
    }

    fn departing(motion: &ListMotion<String>, now: Instant) -> Vec<(usize, String)> {
        motion
            .departing(now, FRAME)
            .map(|(gone, _)| (gone.index, gone.item.clone()))
            .collect()
    }

    #[test]
    fn first_sync_does_not_animate_and_later_changes_do() {
        let start = Instant::now();
        let mut motion = ListMotion::default();
        sync(&mut motion, &["a", "b"], start);
        assert!(!motion.prune(start, FRAME));
        assert_eq!(motion.entering("a", start, FRAME), 1.);

        sync(&mut motion, &["a", "c"], start);
        assert_eq!(motion.entering("c", start, FRAME), 0.);
        assert_eq!(departing(&motion, start), vec![(1, "b".to_owned())]);
        assert!(!motion.prune(start + FRAME, FRAME));
        assert!(departing(&motion, start + FRAME).is_empty());
    }

    #[test]
    fn a_row_that_returns_stops_collapsing() {
        let start = Instant::now();
        let mut motion = ListMotion::default();
        sync(&mut motion, &["a", "b"], start);
        sync(&mut motion, &["a"], start);
        sync(&mut motion, &["a", "b"], start);
        assert!(departing(&motion, start).is_empty());
        assert_eq!(motion.entering("b", start, FRAME), 0.);
    }
}
