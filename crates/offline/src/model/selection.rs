//! 任务多选：勾选集合、Shift 区间扩选的锚点、全选与按可见任务收缩。
//!
//! 「顺序」一律是当前筛选下可见任务的 id（列表顺序）；选中项只会是可见任务，筛选或列表变化后
//! 调用 [`Selection::retain_visible`] 收缩，批量操作不会落到看不见的任务上。

use std::collections::HashSet;

/// 表头 / 全选控件的三态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckState {
    None,
    Some,
    All,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    ids: HashSet<String>,
    /// Shift 扩选的起点：最近一次单独切换（勾选或取消）的任务。
    anchor: Option<String>,
}

impl Selection {
    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    /// 选中的 id，按 `order` 的顺序（批量操作、复制链接按列表顺序）。
    pub(crate) fn ordered<'a>(&self, order: &[&'a str]) -> Vec<&'a str> {
        order
            .iter()
            .copied()
            .filter(|id| self.ids.contains(*id))
            .collect()
    }

    /// 切换一个任务，并把它设为扩选锚点。
    pub(crate) fn toggle(&mut self, id: &str) {
        if !self.ids.remove(id) {
            self.ids.insert(id.to_owned());
        }
        self.anchor = Some(id.to_owned());
    }

    /// Shift 点击：选中锚点到 `id` 之间（含两端）的全部可见任务，已选的保留。锚点不可见或
    /// 没有锚点时等同单独切换。锚点不变，连续 Shift 点击以同一起点扩缩。
    pub(crate) fn extend_to(&mut self, order: &[&str], id: &str) {
        let Some(target) = order.iter().position(|item| *item == id) else {
            return;
        };
        let anchor = self
            .anchor
            .as_deref()
            .and_then(|anchor| order.iter().position(|item| *item == anchor));
        let Some(anchor) = anchor else {
            self.toggle(id);
            return;
        };
        let (start, end) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        if let Some(range) = order.get(start..=end) {
            self.ids.extend(range.iter().map(|item| (*item).to_owned()));
        }
    }

    /// 选中全部可见任务。
    pub(crate) fn select_all(&mut self, order: &[&str]) {
        self.ids = order.iter().map(|id| (*id).to_owned()).collect();
    }

    pub(crate) fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }

    /// 只留仍可见的任务（筛选切换、任务删除 / 变阶段后）。返回是否有变化。
    pub(crate) fn retain_visible(&mut self, order: &[&str]) -> bool {
        if self.ids.is_empty() && self.anchor.is_none() {
            return false;
        }
        let visible: HashSet<&str> = order.iter().copied().collect();
        let before = self.ids.len();
        self.ids.retain(|id| visible.contains(id.as_str()));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| !visible.contains(anchor))
        {
            self.anchor = None;
        }
        self.ids.len() != before
    }

    /// 相对 `order` 的三态：没有可见任务时为 `None`。
    pub(crate) fn state(&self, order: &[&str]) -> CheckState {
        let selected = order.iter().filter(|id| self.ids.contains(**id)).count();
        if selected == 0 {
            CheckState::None
        } else if selected == order.len() {
            CheckState::All
        } else {
            CheckState::Some
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [&str; 5] = ["a", "b", "c", "d", "e"];

    fn ids(selection: &Selection) -> Vec<&str> {
        selection.ordered(&ORDER)
    }

    #[test]
    fn shift_extends_from_anchor_in_both_directions() {
        let mut selection = Selection::default();
        selection.toggle("c");
        selection.extend_to(&ORDER, "e");
        assert_eq!(ids(&selection), ["c", "d", "e"]);
        selection.extend_to(&ORDER, "a");
        assert_eq!(ids(&selection), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn shift_without_visible_anchor_toggles_the_target() {
        let mut selection = Selection::default();
        selection.extend_to(&ORDER, "b");
        assert_eq!(ids(&selection), ["b"]);
        selection.toggle("z");
        selection.extend_to(&ORDER, "d");
        assert_eq!(ids(&selection), ["b", "d"]);
    }

    #[test]
    fn retain_drops_hidden_tasks_and_their_anchor() {
        let mut selection = Selection::default();
        selection.select_all(&ORDER);
        selection.toggle("e");
        assert!(selection.retain_visible(&["a", "c"]));
        assert_eq!(ids(&selection), ["a", "c"]);
        // 锚点 e 已不可见：Shift 点击退化为单独切换。
        selection.extend_to(&["a", "b", "c"], "b");
        assert_eq!(ids(&selection), ["a", "b", "c"]);
        assert!(!selection.retain_visible(&["a", "b", "c"]));
    }

    #[test]
    fn state_reflects_visible_selection() {
        let mut selection = Selection::default();
        assert_eq!(selection.state(&ORDER), CheckState::None);
        assert_eq!(selection.state(&[]), CheckState::None);
        selection.toggle("a");
        assert_eq!(selection.state(&ORDER), CheckState::Some);
        selection.select_all(&ORDER);
        assert_eq!(selection.state(&ORDER), CheckState::All);
        selection.clear();
        assert!(selection.is_empty());
    }
}
