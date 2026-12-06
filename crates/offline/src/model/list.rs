//! 任务列表的本地状态：分页追加、第一页按 id 合并、筛选与计数。

use std::collections::HashSet;

use fluxdown_protocol::{OfflinePhase, OfflineTaskDto, OfflineTaskPageDto};

use crate::strings;

/// 每次轮询最多另行刷新的第一页以外的未结束任务数（每个一次 `agent.offline.get`）。
pub(crate) const TAIL_REFRESH_LIMIT: usize = 6;

/// 列表筛选（只过滤已加载的任务）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TaskFilter {
    #[default]
    All,
    /// 未结束：排队、处理中、未识别的阶段。
    Active,
    Done,
    /// 失败（已取消的任务只出现在「全部」里）。
    Failed,
}

impl TaskFilter {
    pub(crate) const ALL: [Self; 4] = [Self::All, Self::Active, Self::Done, Self::Failed];

    pub(crate) const fn label_key(self) -> &'static str {
        match self {
            Self::All => strings::FILTER_ALL,
            Self::Active => strings::FILTER_ACTIVE,
            Self::Done => strings::FILTER_DONE,
            Self::Failed => strings::FILTER_FAILED,
        }
    }

    pub(crate) fn matches(self, task: &OfflineTaskDto) -> bool {
        match self {
            Self::All => true,
            Self::Active => !task.phase.is_terminal(),
            Self::Done => task.phase == OfflinePhase::Done,
            Self::Failed => task.phase == OfflinePhase::Failed,
        }
    }
}

/// 已加载的任务（最近创建在前）与继续翻页的游标。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TaskList {
    pub(crate) items: Vec<OfflineTaskDto>,
    /// 还有更多页时的游标；`None` = 已加载全部。
    pub(crate) next_cursor: Option<String>,
}

impl TaskList {
    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.next_cursor = None;
    }

    /// 有未结束的任务（需要轮询）。
    pub(crate) fn has_active(&self) -> bool {
        self.items.iter().any(|task| !task.phase.is_terminal())
    }

    /// 有显示保留倒计时的任务（已完成 / 失败且云端给了清理时间）。
    pub(crate) fn has_countdown(&self) -> bool {
        self.items.iter().any(|task| {
            matches!(task.phase, OfflinePhase::Done | OfflinePhase::Failed)
                && task.expires_at.is_some()
        })
    }

    /// 未结束任务的 id。
    pub(crate) fn active_ids(&self) -> HashSet<String> {
        self.items
            .iter()
            .filter(|task| !task.phase.is_terminal())
            .map(|task| task.id.clone())
            .collect()
    }

    /// 之前未结束的任务里，现在已结束（或已不在列表里）的有没有。
    pub(crate) fn any_finished_since(&self, before: &HashSet<String>) -> bool {
        before.iter().any(|id| {
            self.items
                .iter()
                .find(|task| task.id == *id)
                .is_none_or(|task| task.phase.is_terminal())
        })
    }

    /// 满足筛选的任务数。
    pub(crate) fn count(&self, filter: TaskFilter) -> usize {
        self.items
            .iter()
            .filter(|task| filter.matches(task))
            .count()
    }

    /// 满足筛选的任务下标。
    pub(crate) fn visible(&self, filter: TaskFilter) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, task)| filter.matches(task))
            .map(|(index, _)| index)
            .collect()
    }

    /// 满足筛选的任务 id（列表顺序）：多选的「可见顺序」。
    pub(crate) fn visible_ids(&self, filter: TaskFilter) -> Vec<&str> {
        self.items
            .iter()
            .filter(|task| filter.matches(task))
            .map(|task| task.id.as_str())
            .collect()
    }

    pub(crate) fn find(&self, id: &str) -> Option<&OfflineTaskDto> {
        self.items.iter().find(|task| task.id == id)
    }

    /// 更新或插入一个任务（创建结果、详情）：已在列表里的原位替换，否则放到最前。
    pub(crate) fn upsert(&mut self, task: OfflineTaskDto) {
        match self.items.iter_mut().find(|item| item.id == task.id) {
            Some(slot) => *slot = task,
            None => self.items.insert(0, task),
        }
    }

    /// 用拉到的详情刷新列表里已有的任务；任务已不在列表（删除、账号切换）时丢弃。
    pub(crate) fn refresh_existing(&mut self, task: OfflineTaskDto) -> bool {
        match self.items.iter_mut().find(|item| item.id == task.id) {
            Some(slot) => {
                *slot = task;
                true
            }
            None => false,
        }
    }

    pub(crate) fn remove(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|task| task.id != id);
        self.items.len() != before
    }

    /// 合并重拉的第一页。返回第一页刷新不到、仍未结束的任务 id（最多 [`TAIL_REFRESH_LIMIT`] 个，
    /// 靠前的先）：它们留在已加载的后续页里，调用方应另行拉详情刷新，否则进度会停在旧值。
    ///
    /// - 第一页就是全部（没有下一页）：以它为准，云端已删除的任务随之消失。
    /// - 否则：第一页的任务按云端顺序放在最前并替换同 id 的旧数据；旧列表里排在「最后一个仍在
    ///   第一页中的任务」之后的部分（已加载的后续页，以及被新任务挤下去的）原样保留，所以已翻出的
    ///   页不会被收回、滚动位置不被打乱。游标：已有后续页时沿用旧游标，否则取第一页的。
    pub(crate) fn merge_first_page(&mut self, page: OfflineTaskPageDto) -> Vec<String> {
        let OfflineTaskPageDto {
            items: fresh,
            next_cursor,
            ..
        } = page;
        if next_cursor.is_none() {
            self.items = fresh;
            self.next_cursor = None;
            return Vec::new();
        }
        let fresh_ids: HashSet<&str> = fresh.iter().map(|task| task.id.as_str()).collect();
        let tail_start = self
            .items
            .iter()
            .rposition(|task| fresh_ids.contains(task.id.as_str()))
            .map_or(0, |at| at + 1);
        let tail: Vec<OfflineTaskDto> = self
            .items
            .drain(tail_start..)
            .filter(|task| !fresh_ids.contains(task.id.as_str()))
            .collect();
        let keeps_old_cursor = !tail.is_empty() && self.next_cursor.is_some();
        // 留在尾部、没被第一页刷新到的未结束任务：调用方逐个拉详情补刷新（有数量上限）。
        let stale = tail
            .iter()
            .filter(|task| !task.phase.is_terminal())
            .take(TAIL_REFRESH_LIMIT)
            .map(|task| task.id.clone())
            .collect();
        self.items = fresh;
        self.items.extend(tail);
        if !keeps_old_cursor {
            self.next_cursor = next_cursor;
        }
        stale
    }

    /// 追加翻出的下一页：已在列表里的任务（翻页期间被第一页刷新带进来的）原位用新数据覆盖，
    /// 其余追加到末尾。
    pub(crate) fn append_page(&mut self, page: OfflineTaskPageDto) {
        for task in page.items {
            match self.items.iter_mut().find(|item| item.id == task.id) {
                Some(slot) => *slot = task,
                None => self.items.push(task),
            }
        }
        self.next_cursor = page.next_cursor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, phase: OfflinePhase) -> OfflineTaskDto {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": id,
            "source": {"kind": "http"},
            "phase": serde_json::to_value(phase).unwrap(),
            "createdAt": "2026-11-28T00:00:00Z",
        }))
        .unwrap()
    }

    fn page(ids: &[&str], cursor: Option<&str>) -> OfflineTaskPageDto {
        OfflineTaskPageDto {
            signed_in: true,
            items: ids.iter().map(|id| task(id, OfflinePhase::Done)).collect(),
            next_cursor: cursor.map(str::to_owned),
        }
    }

    fn ids(list: &TaskList) -> Vec<&str> {
        list.items.iter().map(|task| task.id.as_str()).collect()
    }

    fn list(ids: &[&str], cursor: Option<&str>) -> TaskList {
        TaskList {
            items: ids.iter().map(|id| task(id, OfflinePhase::Done)).collect(),
            next_cursor: cursor.map(str::to_owned),
        }
    }

    #[test]
    fn filters_follow_phase_semantics() {
        let phases = [
            ("q", OfflinePhase::Queued),
            ("f", OfflinePhase::Fetching),
            ("u", OfflinePhase::Unknown),
            ("d", OfflinePhase::Done),
            ("x", OfflinePhase::Failed),
            ("c", OfflinePhase::Canceled),
        ];
        let list = TaskList {
            items: phases.iter().map(|(id, phase)| task(id, *phase)).collect(),
            next_cursor: None,
        };
        let names = |filter| -> Vec<&str> {
            list.visible(filter)
                .into_iter()
                .map(|index| list.items[index].id.as_str())
                .collect()
        };
        assert_eq!(names(TaskFilter::All).len(), 6);
        assert_eq!(names(TaskFilter::Active), ["q", "f", "u"]);
        assert_eq!(names(TaskFilter::Done), ["d"]);
        assert_eq!(names(TaskFilter::Failed), ["x"]);
    }

    #[test]
    fn complete_first_page_replaces_everything() {
        let mut current = list(&["a", "b", "c"], None);
        current.merge_first_page(page(&["a", "c", "n"], None));
        assert_eq!(ids(&current), ["a", "c", "n"]);
        assert_eq!(current.next_cursor, None);
    }

    #[test]
    fn partial_first_page_keeps_loaded_later_pages() {
        let mut current = list(&["a", "b", "c", "d", "e"], Some("after-e"));
        // 新任务 n 挤进第一页；a 在云端被删除了；b 起的后续页保留，游标沿用旧的。
        current.merge_first_page(page(&["n", "b"], Some("after-b")));
        assert_eq!(ids(&current), ["n", "b", "c", "d", "e"]);
        assert_eq!(current.next_cursor.as_deref(), Some("after-e"));
    }

    #[test]
    fn first_page_only_list_takes_the_new_cursor() {
        let mut current = list(&["a", "b"], Some("after-b"));
        current.merge_first_page(page(&["n", "a"], Some("after-a")));
        // b 被挤到了第二页：留在尾部，游标沿用旧的（它之后才是未加载的）。
        assert_eq!(ids(&current), ["n", "a", "b"]);
        assert_eq!(current.next_cursor.as_deref(), Some("after-b"));
        let mut empty = TaskList::default();
        empty.merge_first_page(page(&["a"], Some("after-a")));
        assert_eq!(ids(&empty), ["a"]);
        assert_eq!(empty.next_cursor.as_deref(), Some("after-a"));
    }

    #[test]
    fn merge_updates_tasks_in_place() {
        let mut current = TaskList {
            items: vec![
                task("a", OfflinePhase::Fetching),
                task("b", OfflinePhase::Done),
            ],
            next_cursor: Some("c".to_owned()),
        };
        let mut fresh = page(&["a", "x"], Some("c2"));
        fresh.items[0] = task("a", OfflinePhase::Done);
        current.merge_first_page(fresh);
        assert_eq!(current.items[0].phase, OfflinePhase::Done);
        assert_eq!(ids(&current), ["a", "x", "b"]);
    }

    #[test]
    fn disjoint_first_page_pushes_the_old_items_down() {
        let mut current = list(&["a", "b"], Some("after-b"));
        current.merge_first_page(page(&["x", "y"], Some("after-y")));
        assert_eq!(ids(&current), ["x", "y", "a", "b"]);
        assert_eq!(current.next_cursor.as_deref(), Some("after-b"));
    }

    #[test]
    fn append_page_dedups_by_id_and_moves_the_cursor() {
        let mut current = list(&["a", "b"], Some("after-b"));
        current.append_page(page(&["b", "c"], None));
        assert_eq!(ids(&current), ["a", "b", "c"]);
        assert_eq!(current.next_cursor, None);
    }

    #[test]
    fn upsert_replaces_in_place_or_prepends() {
        let mut current = list(&["a", "b"], None);
        current.upsert(task("b", OfflinePhase::Failed));
        assert_eq!(ids(&current), ["a", "b"]);
        assert_eq!(
            current.find("b").map(|t| t.phase),
            Some(OfflinePhase::Failed)
        );
        current.upsert(task("n", OfflinePhase::Queued));
        assert_eq!(ids(&current), ["n", "a", "b"]);
    }

    #[test]
    fn remove_reports_whether_anything_changed() {
        let mut current = list(&["a", "b"], None);
        assert!(current.remove("a"));
        assert!(!current.remove("a"));
        assert_eq!(ids(&current), ["b"]);
    }

    #[test]
    fn finished_detection_sees_terminal_transitions_and_disappearances() {
        let mut current = TaskList {
            items: vec![
                task("a", OfflinePhase::Fetching),
                task("b", OfflinePhase::Queued),
            ],
            next_cursor: None,
        };
        assert!(current.has_active());
        let before = current.active_ids();
        assert!(!current.any_finished_since(&before));
        current.items[0].phase = OfflinePhase::Done;
        assert!(current.any_finished_since(&before));
        current.items[0].phase = OfflinePhase::Fetching;
        current.remove("b");
        assert!(current.any_finished_since(&before));
        current.clear();
        assert!(!current.has_active());
    }

    fn task_at(id: &str, phase: OfflinePhase, done: u64) -> OfflineTaskDto {
        let mut task = task(id, phase);
        task.bytes_done = done;
        task
    }

    #[test]
    fn append_page_overwrites_known_tasks_with_the_new_data() {
        let mut current = TaskList {
            items: vec![
                task_at("a", OfflinePhase::Fetching, 1),
                task_at("b", OfflinePhase::Fetching, 1),
            ],
            next_cursor: Some("after-b".to_owned()),
        };
        let next = OfflineTaskPageDto {
            signed_in: true,
            items: vec![
                task_at("b", OfflinePhase::Fetching, 7),
                task_at("c", OfflinePhase::Queued, 0),
            ],
            next_cursor: None,
        };
        current.append_page(next);
        assert_eq!(ids(&current), ["a", "b", "c"]);
        // 同 id 以新数据为准、位置不变；没出现在新页里的旧任务不动。
        assert_eq!(current.items[0].bytes_done, 1);
        assert_eq!(current.items[1].bytes_done, 7);
        assert_eq!(current.next_cursor, None);
    }

    #[test]
    fn merge_reports_unfinished_tasks_the_first_page_cannot_refresh() {
        let mut current = TaskList {
            items: vec![
                task("a", OfflinePhase::Fetching),
                task("b", OfflinePhase::Done),
                task("c", OfflinePhase::Queued),
                task("d", OfflinePhase::Failed),
                task("e", OfflinePhase::Fetching),
            ],
            next_cursor: Some("after-e".to_owned()),
        };
        // 第一页只刷新到 a；b 起是已加载的后续页，其中 c、e 仍未结束。
        let stale = current.merge_first_page(page(&["a"], Some("after-a")));
        assert_eq!(stale, ["c", "e"]);
        assert_eq!(ids(&current), ["a", "b", "c", "d", "e"]);
        // 第一页就是全部：没有刷新不到的任务。
        let stale = current.merge_first_page(page(&["a", "c"], None));
        assert!(stale.is_empty());
    }

    #[test]
    fn tail_refresh_is_bounded() {
        let tail_ids: Vec<String> = (0..TAIL_REFRESH_LIMIT * 3)
            .map(|n| format!("t{n}"))
            .collect();
        let mut current = TaskList {
            items: std::iter::once(task("head", OfflinePhase::Fetching))
                .chain(tail_ids.iter().map(|id| task(id, OfflinePhase::Fetching)))
                .collect(),
            next_cursor: Some("more".to_owned()),
        };
        let stale = current.merge_first_page(page(&["head"], Some("after-head")));
        // 靠前（较新）的先刷新，总数封顶。
        assert_eq!(stale, tail_ids[..TAIL_REFRESH_LIMIT]);
    }

    #[test]
    fn refresh_existing_never_resurrects_a_removed_task() {
        let mut current = list(&["a", "b"], None);
        assert!(current.refresh_existing(task_at("b", OfflinePhase::Done, 9)));
        assert_eq!(current.items[1].bytes_done, 9);
        current.remove("b");
        assert!(!current.refresh_existing(task_at("b", OfflinePhase::Done, 9)));
        assert_eq!(ids(&current), ["a"]);
    }
}
