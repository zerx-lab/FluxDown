//! RSS 订阅和条目的投影、异步加载防串源与动作端口。

use crate::{PortFuture, RssPort, sync::SyncProjection};
use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, DaemonConfigSnapshot, DaemonEvent, DaemonSnapshot, PluginDto,
    QueueDto, RssItemDto, RssSourceDto, ServiceEvent, WsServerMsg, method,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

// A load carries both the selected source and a monotonically changing revision. An event
// snapshot can supersede an in-flight RPC even without switching sources.
pub(crate) struct ItemLoad {
    pub(crate) source_id: String,
    pub(crate) revision: u64,
}

#[derive(Clone, Copy)]
pub(crate) enum SourceDrop {
    Before,
    After,
}

impl SourceDrop {
    fn insertion_index(self, from: usize, target: usize) -> Option<usize> {
        let gap = target + usize::from(matches!(self, Self::After));
        let to = gap - usize::from(from < gap);
        (from != to).then_some(to)
    }
}

struct TaskState {
    status: i32,
    missing: bool,
    #[cfg(target_os = "macos")]
    created: String,
}

impl From<&fluxdown_protocol::TaskDto> for TaskState {
    fn from(task: &fluxdown_protocol::TaskDto) -> Self {
        Self {
            status: task.status,
            missing: task.file_missing,
            #[cfg(target_os = "macos")]
            created: task.created_at.clone(),
        }
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
pub(crate) struct FailedItem {
    epoch: u64,
    source: String,
    guid: String,
    pub(crate) task: String,
    pub(crate) created: String,
}

pub struct RssController {
    pub(crate) port: Arc<dyn RssPort>,
    pub(crate) sources: Vec<RssSourceDto>,
    pub(crate) queues: Vec<QueueDto>,
    /// 设置里的默认下载目录；空时用下载服务实际采用的目录。
    config_dir: String,
    runtime_dir: String,
    /// 已安装插件快照：新建/编辑订阅时据此生成来源（provider）选项。
    pub(crate) plugins: Vec<PluginDto>,
    tasks: HashMap<String, TaskState>,
    /// 任务表仍在分页载入：`tasks` 只是占位，条目关联任务「不在表里」不代表已被删除。
    pub(crate) tasks_loading: bool,
    pub(crate) selected_source: Option<String>,
    pub(crate) items: Vec<RssItemDto>,
    pub(crate) selected: BTreeSet<String>,
    pub(crate) busy: HashSet<String>,
    pub(crate) action_epoch: u64,
    pub(crate) revision: u64,
    pub(crate) loading: bool,
    pub(crate) refresh_busy: bool,
    pub(crate) read_busy: bool,
    pub(crate) disabling: Option<String>,
    disable_epoch: u64,
    pub(crate) delete_busy: bool,
    pub(crate) reorder_busy: bool,
    pub(crate) stale: bool,
    /// 云同步在订阅上的呈现：已同步标记与待补填草稿。
    pub(crate) sync: SyncProjection,
}

impl RssController {
    pub fn new(port: Arc<dyn RssPort>) -> Self {
        Self {
            port,
            sources: Vec::new(),
            queues: Vec::new(),
            config_dir: String::new(),
            runtime_dir: String::new(),
            plugins: Vec::new(),
            tasks: HashMap::new(),
            tasks_loading: false,
            selected_source: None,
            items: Vec::new(),
            selected: BTreeSet::new(),
            busy: HashSet::new(),
            action_epoch: 0,
            revision: 0,
            loading: false,
            refresh_busy: false,
            read_busy: false,
            disabling: None,
            disable_epoch: 0,
            delete_busy: false,
            reorder_busy: false,
            stale: true,
            sync: SyncProjection::default(),
        }
    }

    pub fn replace_snapshot(&mut self, snapshot: &AgentSnapshot) {
        self.absorb_snapshot(&snapshot.daemon);
        self.sync.set_status(&snapshot.sync);
        self.stale = !snapshot.daemon_connected;
    }

    fn absorb_snapshot(&mut self, snapshot: &DaemonSnapshot) {
        self.disabling = None;
        #[cfg(target_os = "macos")]
        self.reset_actions();
        self.tasks_loading = snapshot.task_total.is_some();
        self.tasks = snapshot
            .tasks
            .iter()
            .map(|task| (task.task_id.clone(), TaskState::from(task)))
            .collect();
        self.queues.clone_from(&snapshot.queues);
        self.set_config_dir(&snapshot.config);
        self.runtime_dir
            .clone_from(&snapshot.runtime_stats.save_dir);
        self.plugins.clone_from(&snapshot.plugins);
        self.absorb_sources(&snapshot.rss_sources);
        self.invalidate_items();
    }

    fn set_config_dir(&mut self, config: &DaemonConfigSnapshot) {
        self.config_dir = config
            .values
            .get("default_save_dir")
            .cloned()
            .unwrap_or_default();
    }

    /// 队列没有单独设置目录时的保存位置。
    pub(crate) fn default_save_dir(&self) -> &str {
        if self.config_dir.trim().is_empty() {
            &self.runtime_dir
        } else {
            &self.config_dir
        }
    }

    fn absorb_sources(&mut self, sources: &[RssSourceDto]) {
        // An edited source can reuse the ID without retaining the old feed's items.
        #[cfg(target_os = "macos")]
        if let Some(id) = &self.selected_source
            && let Some(old) = self.sources.iter().find(|s| &s.source_id == id)
            && let Some(new) = sources.iter().find(|s| &s.source_id == id)
            && (old.provider_id != new.provider_id
                || old.provider_config != new.provider_config
                || old.url != new.url)
        {
            self.items.clear();
            self.selected.clear();
            self.reset_actions();
            self.invalidate_items();
        }
        self.sources.clear();
        self.sources.extend_from_slice(sources);
        self.sources.sort_unstable_by(|left, right| {
            left.position
                .cmp(&right.position)
                .then_with(|| left.source_id.cmp(&right.source_id))
        });
        let selected_exists = self
            .selected_source
            .as_ref()
            .is_some_and(|id| self.sources.iter().any(|source| &source.source_id == id));
        if !selected_exists {
            self.selected_source = self.sources.first().map(|source| source.source_id.clone());
            self.items.clear();
            self.selected.clear();
            self.reset_actions();
            self.invalidate_items();
        }
    }

    fn reset_actions(&mut self) {
        self.action_epoch = self.action_epoch.wrapping_add(1);
        self.busy.clear();
        self.refresh_busy = false;
        self.read_busy = false;
    }

    fn invalidate_items(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.loading = false;
    }

    /// 应用一条服务事件；返回 RSS 页可见状态是否可能变化（无关事件与原值写入返回 `false`，
    /// 供视图跳过重绘——下载进度帧会高频到达）。
    pub fn apply_event(&mut self, event: &ServiceEvent) -> bool {
        let ServiceEvent::Agent(event) = event else {
            return false;
        };
        match event {
            AgentEvent::DaemonSnapshotReplaced(snapshot)
            | AgentEvent::Daemon(DaemonEvent::SnapshotReplaced(snapshot)) => {
                self.absorb_snapshot(snapshot);
                self.stale = false;
                true
            }
            AgentEvent::DaemonConnectionChanged(connected) => {
                if *connected {
                    self.stale = false;
                } else {
                    self.mark_stale();
                }
                true
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::RssSourcesChanged { sources })) => {
                self.absorb_sources(sources);
                true
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::RssItemsChanged {
                source_id,
                items,
                ..
            })) => {
                let selected = self.selected_source.as_deref() == Some(source_id);
                if selected {
                    self.invalidate_items();
                    // A full event only covers page one. Keep the current selection and
                    // complete list until the view has reloaded all pages.
                    if !self.needs_item_reload(items) {
                        self.items.clone_from(items);
                        self.retain_existing_selection();
                    }
                }
                selected
            }
            // 默认目录同样只在打开编辑器时读取。
            AgentEvent::Daemon(DaemonEvent::ConfigChanged(config)) => {
                self.set_config_dir(config);
                false
            }
            AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(stats)) => {
                if self.runtime_dir != stats.save_dir {
                    self.runtime_dir.clone_from(&stats.save_dir);
                }
                false
            }
            // 插件列表只在打开编辑器时读取，变化本身不影响 RSS 页可见内容。
            AgentEvent::Daemon(DaemonEvent::PluginsChanged(plugins)) => {
                self.plugins.clone_from(plugins);
                false
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::PluginAutoDisabled {
                identity,
                reason,
            })) => {
                if let Some(plugin) = self
                    .plugins
                    .iter_mut()
                    .find(|plugin| plugin.identity == *identity)
                {
                    plugin.enabled = false;
                    plugin.disabled_reason.clone_from(reason);
                }
                false
            }
            AgentEvent::Daemon(DaemonEvent::RssChanged { source_id, .. }) => {
                let selected = self.selected_source.as_deref() == Some(source_id);
                if selected {
                    self.invalidate_items();
                }
                selected
            }
            AgentEvent::Daemon(DaemonEvent::TaskChanged(task)) => self.update_task(task),
            AgentEvent::Daemon(DaemonEvent::TasksChanged(tasks)) => {
                let mut changed = false;
                for task in tasks {
                    changed |= self.update_task(task);
                }
                changed
            }
            AgentEvent::Daemon(DaemonEvent::TaskDeleted { task_id }) => {
                self.tasks.remove(task_id).is_some()
            }
            AgentEvent::Daemon(DaemonEvent::TasksDeleted { task_ids }) => {
                let mut changed = false;
                for task_id in task_ids {
                    changed |= self.tasks.remove(task_id).is_some();
                }
                changed
            }
            // 任务表整表重载宣告：清空并进入加载态，完整表由会话分页载入后以快照信号送达。
            AgentEvent::Daemon(DaemonEvent::TablesReloading { tasks: Some(_), .. }) => {
                self.tasks.clear();
                self.tasks_loading = true;
                true
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TasksSnapshot { tasks })) => {
                self.tasks = tasks
                    .iter()
                    .map(|task| (task.task_id.clone(), TaskState::from(task)))
                    .collect();
                true
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                status,
                error_message,
                ..
            })) => {
                if *status == 4 && error_message == "deleted" {
                    self.tasks.remove(task_id).is_some()
                } else if let Some(task) = self.tasks.get_mut(task_id) {
                    let changed = task.status != *status;
                    task.status = *status;
                    changed
                } else {
                    false
                }
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::FileMissingChanged {
                updates,
            })) => {
                let mut changed = false;
                for update in updates {
                    if let Some(task) = self.tasks.get_mut(&update.task_id)
                        && task.missing != update.missing
                    {
                        task.missing = update.missing;
                        changed = true;
                    }
                }
                changed
            }
            AgentEvent::SyncChanged(sync) => {
                self.sync.set_status(sync);
                true
            }
            _ => false,
        }
    }

    pub fn mark_stale(&mut self) {
        self.stale = true;
        self.disabling = None;
        self.reset_actions();
        self.invalidate_items();
    }

    pub fn sources(&self) -> &[RssSourceDto] {
        &self.sources
    }
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    pub(crate) fn begin_disable(
        &mut self,
        source_id: &str,
        updated_at: i64,
    ) -> Option<(u64, PortFuture<serde_json::Value>)> {
        if self.stale || self.delete_busy || self.disabling.is_some() {
            return None;
        }
        if !self.sources.iter().any(|source| {
            source.source_id == source_id && source.enabled && source.updated_at == updated_at
        }) {
            return None;
        }
        self.disabling = Some(source_id.to_owned());
        self.disable_epoch = self.disable_epoch.wrapping_add(1);
        let future = self.port.call(
            method::DAEMON_RSS_DISABLE_SOURCE,
            serde_json::json!({"sourceId": source_id}),
        );
        Some((self.disable_epoch, future))
    }

    pub(crate) fn finish_disable(&mut self, epoch: u64, updated_at: i64) -> bool {
        if self.disable_epoch != epoch {
            return false;
        }
        let Some(id) = self.disabling.take() else {
            return false;
        };
        self.sources.iter().any(|source| {
            source.source_id == id && source.enabled && source.updated_at == updated_at
        })
    }

    pub fn delete(&self, source_id: String) -> PortFuture<serde_json::Value> {
        if self.stale {
            return unavailable();
        }
        self.port.call(
            method::DAEMON_RSS_DELETE_SOURCE,
            serde_json::json!({"sourceId": source_id}),
        )
    }
    pub fn refresh(&self, source_id: String) -> PortFuture<serde_json::Value> {
        if self.stale {
            return unavailable();
        }
        self.port.call(
            method::DAEMON_RSS_REFRESH_SOURCE,
            serde_json::json!({"sourceId": source_id}),
        )
    }

    pub(crate) fn reorder_sources(
        &mut self,
        source_id: &str,
        target_id: &str,
        drop: SourceDrop,
    ) -> Option<PortFuture<serde_json::Value>> {
        if self.stale || self.reorder_busy {
            return None;
        }
        let from = self
            .sources
            .iter()
            .position(|row| row.source_id == source_id)?;
        let target = self
            .sources
            .iter()
            .position(|row| row.source_id == target_id)?;
        let to = drop.insertion_index(from, target)?;
        let mut source_ids: Vec<_> = self
            .sources
            .iter()
            .map(|row| row.source_id.as_str())
            .collect();
        if from < to {
            source_ids[from..=to].rotate_left(1);
        } else {
            source_ids[to..=from].rotate_right(1);
        }
        // 源列表只消费 daemon 的事件；失败时无需回滚，也不会覆盖其他设备的新顺序。
        self.reorder_busy = true;
        Some(self.port.call(
            method::DAEMON_RSS_REORDER_SOURCES,
            serde_json::json!({"sourceIds": source_ids}),
        ))
    }

    pub(crate) fn finish_reorder_sources(&mut self) {
        self.reorder_busy = false;
    }

    pub(crate) fn read_all(&self, source_id: &str) -> PortFuture<serde_json::Value> {
        if self.stale {
            return unavailable();
        }
        self.port.call(
            method::DAEMON_RSS_ITEM_ACTION,
            serde_json::json!({"sourceId": source_id, "action": "readAll"}),
        )
    }

    pub(crate) fn select_source(&mut self, id: &str) -> bool {
        if self.selected_source.as_deref() == Some(id)
            || !self.sources.iter().any(|source| source.source_id == id)
        {
            return false;
        }
        self.selected_source = Some(id.to_owned());
        self.items.clear();
        self.selected.clear();
        self.reset_actions();
        self.invalidate_items();
        true
    }

    pub(crate) fn needs_item_reload(&self, event: &[RssItemDto]) -> bool {
        event.len() >= crate::items::PAGE_SIZE || self.items.len() > crate::items::PAGE_SIZE
    }

    pub(crate) fn load_items(&mut self) -> Option<ItemLoad> {
        if self.stale {
            return None;
        }
        let source_id = self.selected_source.clone()?;
        self.invalidate_items();
        self.loading = true;
        Some(ItemLoad {
            source_id,
            revision: self.revision,
        })
    }

    pub(crate) fn finish_load(
        &mut self,
        source_id: &str,
        revision: u64,
        result: Result<Vec<RssItemDto>, fluxdown_protocol::RpcErrorData>,
    ) -> bool {
        if self.stale
            || self.selected_source.as_deref() != Some(source_id)
            || self.revision != revision
        {
            return false;
        }
        self.loading = false;
        match result {
            Ok(items) => {
                self.items = items;
                self.retain_existing_selection();
                true
            }
            Err(_) => false,
        }
    }

    fn retain_existing_selection(&mut self) {
        if !self.selected.is_empty() {
            let known: HashSet<_> = self.items.iter().map(|item| item.guid.as_str()).collect();
            self.selected.retain(|guid| known.contains(guid.as_str()));
        }
    }

    pub(crate) fn visible_indices(&self, query: &str, oldest_first: bool) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        let mut indices: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.title.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect();
        indices.sort_by(|&ai, &bi| {
            let a = &self.items[ai];
            let b = &self.items[bi];
            let missing = (a.pub_date <= 0).cmp(&(b.pub_date <= 0));
            if missing != std::cmp::Ordering::Equal {
                return missing;
            }
            let date = if oldest_first {
                a.pub_date.cmp(&b.pub_date)
            } else {
                b.pub_date.cmp(&a.pub_date)
            };
            date.then(ai.cmp(&bi))
        });
        indices
    }

    pub(crate) fn select_visible(&mut self, query: &str, oldest_first: bool, checked: bool) {
        for index in self.visible_indices(query, oldest_first) {
            let guid = &self.items[index].guid;
            if checked {
                self.selected.insert(guid.clone());
            } else {
                self.selected.remove(guid);
            }
        }
    }

    /// Eligible bulk-download items are new or initial history rows with a usable link.
    pub(crate) fn bulk_download_candidates<'a>(
        &'a self,
        query: &str,
        oldest_first: bool,
    ) -> impl Iterator<Item = &'a str> {
        self.visible_indices(query, oldest_first)
            .into_iter()
            .filter_map(|index| self.items.get(index))
            .filter(|item| self.is_bulk_download_candidate(item))
            .map(|item| item.guid.as_str())
    }

    pub(crate) fn confirmed_bulk_download(
        &self,
        source_id: &str,
        query: &str,
        oldest_first: bool,
        confirmed: &HashSet<String>,
    ) -> Option<Vec<String>> {
        if self.stale || self.loading || self.selected_source.as_deref() != Some(source_id) {
            return None;
        }
        let current: Vec<_> = self.bulk_download_candidates(query, oldest_first).collect();
        (current.len() == confirmed.len() && current.iter().all(|guid| confirmed.contains(*guid)))
            .then(|| current.into_iter().map(str::to_owned).collect())
    }

    pub(crate) fn is_bulk_download_candidate(&self, item: &RssItemDto) -> bool {
        self.selected_source.as_deref() == Some(item.source_id.as_str())
            && matches!(item.status, 0 | 5)
            && (!item.link.trim().is_empty() || !item.enclosure_url.trim().is_empty())
            && (self.busy.is_empty()
                || !self
                    .busy
                    .contains(&format!("{}\0{}", item.source_id, item.guid)))
    }

    fn update_task(&mut self, task: &fluxdown_protocol::TaskDto) -> bool {
        if let Some(state) = self.tasks.get_mut(&task.task_id) {
            #[cfg(target_os = "macos")]
            if state.created != task.created_at {
                *state = TaskState::from(task);
                return true;
            }
            let changed = (state.status, state.missing) != (task.status, task.file_missing);
            state.status = task.status;
            state.missing = task.file_missing;
            changed
        } else {
            self.tasks
                .insert(task.task_id.clone(), TaskState::from(task));
            true
        }
    }

    pub(crate) fn task_status(&self, item: &RssItemDto) -> Option<(i32, bool)> {
        (item.status == 1 && !item.task_id.is_empty())
            .then(|| self.tasks.get(&item.task_id))
            .flatten()
            .map(|task| (task.status, task.missing))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn creation_failure_key(&self, item: &RssItemDto) -> Option<&'static str> {
        if item.status == 1 {
            return None;
        }
        let source = self
            .sources
            .iter()
            .find(|s| s.source_id == item.source_id)?;
        Some(
            if crate::provider::directory_provider(&source.provider_id) {
                "rssDirectoryTaskFailed"
            } else {
                "rssReasonTorrentFetchFailed"
            },
        )
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn selected_attempt(&self) -> Option<(u64, i64, i64, i32)> {
        let id = self.selected_source.as_ref()?;
        let source = self.sources.iter().find(|source| &source.source_id == id)?;
        Some((
            self.revision,
            source.last_fetch_at,
            source.last_success_at,
            source.fail_count,
        ))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn failed_item(&self, item: &RssItemDto) -> Option<FailedItem> {
        if self.stale
            || self.loading
            || self.tasks_loading
            || item.status != 1
            || self.selected_source.as_deref() != Some(&item.source_id)
            || item.task_id.is_empty()
        {
            return None;
        }
        let task = self.tasks.get(&item.task_id)?;
        (task.status == 4 && !task.created.is_empty()).then(|| FailedItem {
            epoch: self.action_epoch,
            source: item.source_id.clone(),
            guid: item.guid.clone(),
            task: item.task_id.clone(),
            created: task.created.clone(),
        })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn still_failed(&self, target: &FailedItem) -> bool {
        !self.stale
            && !self.tasks_loading
            && self.action_epoch == target.epoch
            && self.selected_source.as_deref() == Some(&target.source)
            && self
                .tasks
                .get(&target.task)
                .is_some_and(|task| task.status == 4 && task.created == target.created)
            && self.items.iter().any(|item| {
                item.source_id == target.source
                    && item.guid == target.guid
                    && item.status == 1
                    && item.task_id == target.task
            })
    }
    fn begin_action(&mut self, source_id: &str, guid: &str) -> bool {
        !self.stale
            && self.selected_source.as_deref() == Some(source_id)
            && self.items.iter().any(|item| item.guid == guid)
            && self.busy.insert(format!("{source_id}\0{guid}"))
    }

    pub(crate) fn begin_actions(&mut self, source_id: &str, guids: &mut Vec<String>) {
        if guids.len() <= 1 {
            guids.retain(|guid| self.begin_action(source_id, guid));
            return;
        }
        if self.stale || self.selected_source.as_deref() != Some(source_id) {
            guids.clear();
            return;
        }
        let known: HashSet<_> = self.items.iter().map(|item| item.guid.as_str()).collect();
        guids.retain(|guid| {
            known.contains(guid.as_str()) && self.busy.insert(format!("{source_id}\0{guid}"))
        });
    }

    pub(crate) fn finish_action(
        &mut self,
        source_id: &str,
        guid: &str,
        epoch: u64,
        succeeded: bool,
    ) {
        if epoch != self.action_epoch || self.selected_source.as_deref() != Some(source_id) {
            return;
        }
        self.busy.remove(&format!("{source_id}\0{guid}"));
        if succeeded {
            self.selected.remove(guid);
        }
    }

    pub(crate) fn status_key(&self, item: &RssItemDto) -> &'static str {
        match item.status {
            1 => match self.task_status(item) {
                Some((0, _)) => "statusPending",
                Some((1, _)) => "statusDownloading",
                Some((2, _)) => "statusPaused",
                Some((3, true)) => "statusIncomplete",
                Some((3, false)) => "statusCompleted",
                Some((4, _)) => "statusError",
                Some((5, _)) => "statusPreparing",
                Some(_) => "rssTaskCreated",
                None if self.tasks_loading => "rssTaskLoading",
                None => "rssTaskMissing",
            },
            2 => match item.reason.as_str() {
                "duplicate_torrent" => "rssStatusDuplicateTorrent",
                "task_removed" => "rssStatusTaskRemoved",
                _ => "rssStatusIgnored",
            },
            3 => "rssStatusFiltered",
            4 => "rssStatusDuplicate",
            5 => "rssStatusHistory",
            _ => "rssStatusNew",
        }
    }
}

fn unavailable() -> PortFuture<serde_json::Value> {
    Box::pin(async {
        Err(fluxdown_protocol::RpcErrorData::new(
            fluxdown_protocol::ApplicationErrorCode::Unavailable,
            true,
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, sync::Arc};

    use fluxdown_protocol::{
        AgentEvent, AgentSnapshot, DaemonEvent, RssItemDto, RssSourceDto, ServiceEvent, TaskDto,
        WsServerMsg,
    };
    use serde_json::json;

    use super::{RssController, RssPort, SourceDrop};
    use crate::PortFuture;

    struct Port;
    impl RssPort for Port {
        fn call(&self, _: &'static str, _: serde_json::Value) -> PortFuture<serde_json::Value> {
            Box::pin(async { Ok(json!([])) })
        }

        fn image(&self, _: String, _: String, _: usize) -> PortFuture<Vec<u8>> {
            Box::pin(async {
                Err(fluxdown_protocol::RpcErrorData::new(
                    fluxdown_protocol::ApplicationErrorCode::Unavailable,
                    true,
                ))
            })
        }
    }

    fn source(id: &str) -> Result<RssSourceDto, serde_json::Error> {
        serde_json::from_value(json!({"sourceId": id, "url": format!("https://example.org/{id}")}))
    }

    #[test]
    fn disabling_failed_sources_waits_for_daemon_and_rejects_stale_actions()
    -> Result<(), serde_json::Error> {
        struct DisablePort;
        impl RssPort for DisablePort {
            fn call(
                &self,
                method: &'static str,
                params: serde_json::Value,
            ) -> PortFuture<serde_json::Value> {
                assert_eq!(method, fluxdown_protocol::method::DAEMON_RSS_DISABLE_SOURCE);
                assert_eq!(params, json!({"sourceId": "a"}));
                Box::pin(async { Ok(json!({"ok": false})) })
            }

            fn image(&self, id: String, guid: String, index: usize) -> PortFuture<Vec<u8>> {
                Port.image(id, guid, index)
            }
        }

        let mut controller = RssController::new(Arc::new(DisablePort));
        let mut initial = snapshot()?;
        let source = &mut initial.daemon.rss_sources[0];
        source.provider_config = r#"{"password":"private"}"#.to_owned();
        source.enabled = true;
        source.updated_at = 15;
        source.last_error = "remoteAuth".to_owned();
        controller.replace_snapshot(&initial);
        assert!(controller.begin_disable("missing", 15).is_none());
        assert!(controller.begin_disable("a", 14).is_none());
        let (epoch, _request) = controller.begin_disable("a", 15).unwrap();
        assert!(controller.begin_disable("a", 15).is_none());
        assert!(controller.sources[0].enabled);
        assert!(controller.finish_disable(epoch, 15));
        let (old, _retry) = controller.begin_disable("a", 15).unwrap();
        controller.mark_stale();
        assert!(controller.begin_disable("a", 15).is_none());
        controller.replace_snapshot(&initial);
        let (current, _after_reconnect) = controller.begin_disable("a", 15).unwrap();
        assert!(!controller.finish_disable(old, 15));
        assert!(controller.begin_disable("a", 15).is_none());
        initial.daemon.rss_sources[0].enabled = false;
        controller.absorb_sources(&initial.daemon.rss_sources);
        assert!(!controller.finish_disable(current, 15));
        assert!(controller.begin_disable("a", 15).is_none());
        Ok(())
    }

    #[test]
    fn source_reorder_drop_resolves_edges_and_skips_unchanged_gaps() {
        use SourceDrop::{After, Before};

        assert_eq!(Before.insertion_index(2, 0), Some(0));
        assert_eq!(After.insertion_index(0, 2), Some(2));
        assert_eq!(Before.insertion_index(0, 2), Some(1));
        assert_eq!(After.insertion_index(2, 0), Some(1));
        assert_eq!(Before.insertion_index(1, 0), Some(0));
        assert_eq!(After.insertion_index(0, 1), Some(1));
        assert_eq!(Before.insertion_index(0, 1), None);
        assert_eq!(After.insertion_index(1, 0), None);
        assert_eq!(Before.insertion_index(1, 1), None);
        assert_eq!(After.insertion_index(1, 1), None);
    }

    #[test]
    fn source_reorder_waits_for_daemon_and_keeps_source_and_item_selection()
    -> Result<(), serde_json::Error> {
        let mut controller = RssController::new(Arc::new(Port));
        let mut initial = snapshot()?;
        // Tied positions can arrive while a different device is syncing subscriptions.
        initial.daemon.rss_sources.reverse();
        controller.replace_snapshot(&initial);
        assert_eq!(controller.selected_source.as_deref(), Some("a"));
        controller.items.push(item("a", "guid", "title", 0, 0, ""));
        controller.selected.insert("guid".to_owned());

        assert!(
            controller
                .reorder_sources("a", "missing", SourceDrop::After)
                .is_none()
        );
        assert!(
            controller
                .reorder_sources("missing", "b", SourceDrop::Before)
                .is_none()
        );
        assert!(
            controller
                .reorder_sources("a", "b", SourceDrop::Before)
                .is_none()
        );
        assert!(
            controller
                .reorder_sources("a", "b", SourceDrop::After)
                .is_some()
        );
        assert_eq!(controller.sources[0].source_id, "a");
        assert!(
            controller
                .reorder_sources("b", "a", SourceDrop::Before)
                .is_none()
        );

        // A failed request produces no source event, leaving the old order available for retry.
        controller.finish_reorder_sources();
        assert_eq!(controller.sources[0].source_id, "a");
        assert!(
            controller
                .reorder_sources("a", "b", SourceDrop::After)
                .is_some()
        );

        let mut sources = initial.daemon.rss_sources;
        sources[1].position = 1;
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::Engine(WsServerMsg::RssSourcesChanged { sources }),
        )));
        assert_eq!(controller.sources[0].source_id, "b");
        assert_eq!(controller.selected_source.as_deref(), Some("a"));
        assert_eq!(controller.items[0].guid, "guid");
        assert!(controller.selected.contains("guid"));
        Ok(())
    }

    fn item(
        source_id: &str,
        guid: &str,
        title: &str,
        date: i64,
        status: i32,
        task_id: &str,
    ) -> RssItemDto {
        RssItemDto {
            source_id: source_id.into(),
            guid: guid.into(),
            title: title.into(),
            link: String::new(),
            enclosure_url: String::new(),
            enclosure_length: 0,
            pub_date: date,
            fetched_at: 0,
            status,
            task_id: task_id.into(),
            episode_key: String::new(),
            reason: String::new(),
            image_count: 0,
        }
    }

    struct ItemPort(fn(&str, serde_json::Value) -> serde_json::Value);

    impl RssPort for ItemPort {
        fn call(
            &self,
            method: &'static str,
            params: serde_json::Value,
        ) -> PortFuture<serde_json::Value> {
            Box::pin(std::future::ready(Ok((self.0)(method, params))))
        }

        fn image(&self, id: String, guid: String, index: usize) -> PortFuture<Vec<u8>> {
            Port.image(id, guid, index)
        }
    }

    fn ready<T>(future: impl Future<Output = T>) -> T {
        use std::task::{Context, Poll, Waker};

        match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("item test port should resolve immediately"),
        }
    }

    #[test]
    fn full_event_keeps_last_page_and_selection_through_reload()
    -> Result<(), Box<dyn std::error::Error>> {
        let port = Arc::new(ItemPort(|method, params| {
            assert_eq!(method, fluxdown_protocol::method::DAEMON_RSS_GET_ITEMS);
            assert_eq!(params["sourceId"], "a");
            let offset = params["offset"].as_u64().unwrap();
            assert!(matches!(offset, 0 | 500));
            let rows: Vec<_> = (offset..501)
                .take(500)
                .map(|i| item("a", &i.to_string(), "", 1, 0, ""))
                .collect();
            json!(rows)
        }));
        let mut controller = RssController::new(port.clone());
        controller.replace_snapshot(&snapshot()?);
        let load = controller.load_items().unwrap();
        let rows = ready(crate::items::load(port.as_ref(), "a", || true));
        assert!(controller.finish_load("a", load.revision, rows));
        assert_eq!(controller.items.last().unwrap().guid, "500");
        controller.selected.insert("500".into());
        let page = controller.items[..500].to_vec();
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::Engine(WsServerMsg::RssItemsChanged {
                source_id: "a".into(),
                items: page,
                added_count: Some(0),
                notify_titles: vec![],
            }),
        )));
        assert_eq!(controller.items.last().unwrap().guid, "500");
        let next = controller.load_items().unwrap();
        let rows = ready(crate::items::load(port.as_ref(), "a", || true));
        assert!(controller.finish_load("a", next.revision, rows));
        assert!(controller.selected.contains("500"));
        let mut guids = vec!["500".into(), "missing".into(), "0".into(), "0".into()];
        controller.begin_actions("a", &mut guids);
        assert_eq!(guids, ["500", "0"]);
        Ok(())
    }

    #[test]
    fn old_host_repeating_first_page_stops_at_500() {
        let port = ItemPort(|_, params| {
            assert!(params["offset"].as_u64().unwrap() <= 500);
            let rows: Vec<_> = (0..500)
                .map(|i| item("a", &i.to_string(), "", 1, 0, ""))
                .collect();
            json!(rows)
        });
        let rows = ready(crate::items::load(&port, "a", || true)).unwrap();
        assert_eq!(rows.len(), 500);
        assert_eq!(rows.last().unwrap().guid, "499");
    }

    #[test]
    fn download_batches_count_only_confirmed_items() {
        let port = ItemPort(|method, params| {
            assert_eq!(method, fluxdown_protocol::method::DAEMON_RSS_ITEM_ACTION);
            assert!(params.get("guid").is_none());
            assert_eq!(params["sourceId"], "a");
            assert_eq!(params["action"], "download");
            let guids = params["guids"].as_array().unwrap();
            assert!(guids.len() <= 16);
            if guids[0] == "496" {
                return json!({"ok": true});
            }
            if guids[0] == "0" {
                assert_eq!(guids.len(), 16);
                return json!({"ok": true, "done": 13, "failed": 3});
            }
            json!({"ok": true, "done": guids.len(), "failed": 0})
        });
        let guids: Vec<_> = (0..501).map(|i| i.to_string()).collect();
        let accepted: Vec<_> = crate::items::batches(&guids, "download")
            .map(|batch| ready(crate::items::act(&port, "a", "download", batch)))
            .collect();
        assert_eq!(accepted.len(), 32);
        assert_eq!(accepted[0], 13);
        assert_eq!(accepted[31], 0);
        assert!(accepted[1..31].iter().all(|count| *count == 16));
        assert_eq!(accepted.iter().sum::<usize>(), 493);
    }

    #[test]
    fn bulk_download_includes_initial_history_but_not_duplicates_or_other_sources() {
        let mut controller = RssController::new(Arc::new(Port));
        controller.stale = false;
        controller.selected_source = Some("a".into());
        controller.items = [
            ("a", "new", 0),
            ("a", "history", 5),
            ("a", "downloaded", 1),
            ("a", "ignored", 2),
            ("a", "filtered", 3),
            ("a", "duplicate", 4),
            ("a", "no-link", 5),
            ("b", "other", 5),
        ]
        .into_iter()
        .map(|(source, guid, status)| {
            let mut row = item(source, guid, guid, 0, status, "");
            if guid != "no-link" {
                row.enclosure_url = format!("https://example.org/{guid}");
            }
            row
        })
        .collect();
        assert_eq!(
            controller
                .bulk_download_candidates("", false)
                .collect::<Vec<_>>(),
            ["new", "history"]
        );
        assert!(controller.begin_action("a", "new"));
        assert_eq!(
            controller
                .bulk_download_candidates("", false)
                .collect::<Vec<_>>(),
            ["history"]
        );
    }

    #[test]
    fn bulk_download_candidates_are_limited_to_search_and_current_eligibility() {
        let mut controller = RssController::new(Arc::new(Port));
        controller.stale = false;
        controller.selected_source = Some("a".into());
        controller.items = [
            ("a", "match-new", "Match new", 0, true),
            ("a", "match-history", "Match history", 5, true),
            ("a", "hidden", "Hidden result", 0, true),
            ("a", "no-link", "Match no link", 5, false),
            ("a", "handled", "Match handled", 4, true),
        ]
        .into_iter()
        .map(|(source, guid, title, status, has_link)| {
            let mut row = item(source, guid, title, 0, status, "");
            if has_link {
                row.link = format!("https://example.org/{guid}");
            }
            row
        })
        .collect();
        let confirmed: HashSet<_> = ["match-new".to_owned(), "match-history".to_owned()].into();
        assert_eq!(
            controller.confirmed_bulk_download("a", "match", true, &confirmed),
            Some(vec!["match-new".to_owned(), "match-history".to_owned()])
        );
        assert!(controller.begin_action("a", "match-new"));
        assert_eq!(
            controller.confirmed_bulk_download("a", "match", false, &confirmed),
            None
        );
        // A refresh might replace a candidate without changing the count.
        controller.items[2].title = "Match replacement".to_owned();
        assert_eq!(
            controller.confirmed_bulk_download("a", "match", false, &confirmed),
            None
        );
        assert!(controller.is_bulk_download_candidate(&controller.items[1]));
        controller.items[1].status = 4;
        assert!(!controller.is_bulk_download_candidate(&controller.items[1]));
        assert_eq!(
            controller
                .bulk_download_candidates("", false)
                .collect::<Vec<_>>(),
            ["hidden"]
        );
    }

    fn snapshot() -> Result<AgentSnapshot, serde_json::Error> {
        Ok(AgentSnapshot {
            daemon_connected: true,
            daemon: fluxdown_protocol::DaemonSnapshot {
                rss_sources: vec![source("a")?, source("b")?],
                ..Default::default()
            },
            ..Default::default()
        })
    }

    fn progress(status: i32, error_message: &str) -> ServiceEvent {
        ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
            WsServerMsg::TaskProgress {
                task_id: "task".into(),
                status,
                downloaded_bytes: 0,
                total_bytes: 0,
                speed: 0,
                upload_speed: 0,
                file_name: String::new(),
                save_dir: String::new(),
                url: String::new(),
                error_message: error_message.into(),
                uploaded_bytes: 0,
                seeding_status: 0,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            },
        )))
    }

    fn task(status: i32) -> Result<TaskDto, serde_json::Error> {
        serde_json::from_value(json!({
            "taskId": "task", "url": "https://example.org/file", "fileName": "file",
            "saveDir": "/tmp", "status": status, "downloadedBytes": 0,
            "totalBytes": 0, "errorMessage": "", "createdAt": "1",
            "proxyUrl": "", "queueId": "", "checksum": ""
        }))
    }

    #[test]
    fn visible_selection_preserves_hidden_items_and_failed_actions()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot()?);
        let entries = vec![
            item("a", "new", "Alpha new", 100, 0, ""),
            item("a", "same", "Alpha same", 100, 0, ""),
            item("a", "old", "Other old", 30, 0, ""),
            item("a", "undated", "Alpha unknown", 0, 0, ""),
        ];
        let load = controller
            .load_items()
            .ok_or("expected selected source load")?;
        assert!(controller.finish_load(&load.source_id, load.revision, Ok(entries)));
        let guids = |indices: Vec<usize>| {
            indices
                .into_iter()
                .map(|i| controller.items[i].guid.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            guids(controller.visible_indices("", false)),
            ["new", "same", "old", "undated"]
        );
        assert_eq!(
            guids(controller.visible_indices("", true)),
            ["old", "new", "same", "undated"]
        );
        controller.selected.insert("old".into());
        controller.select_visible("ALPHA", false, true);
        assert_eq!(controller.selected.len(), 4);
        controller.select_visible("Alpha", false, false);
        assert_eq!(
            controller
                .selected
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["old"]
        );
        let epoch = controller.action_epoch;
        assert!(controller.begin_action("a", "old"));
        assert!(!controller.begin_action("a", "old"));
        controller.finish_action("a", "old", epoch, false);
        assert!(controller.selected.contains("old"));
        assert!(controller.begin_action("a", "old"));
        controller.finish_action("a", "old", epoch, true);
        assert!(controller.selected.is_empty());
        Ok(())
    }

    #[test]
    fn late_rpc_cannot_replace_another_source_or_newer_event()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot()?);
        let from_a = controller.load_items().ok_or("expected source a load")?;
        assert!(controller.select_source("b"));
        let from_b = controller.load_items().ok_or("expected source b load")?;
        assert!(!controller.finish_load(
            &from_a.source_id,
            from_a.revision,
            Ok(vec![item("a", "old", "Old", 1, 0, "")])
        ));
        let newer = item("b", "new", "New", 2, 0, "");
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::Engine(WsServerMsg::RssItemsChanged {
                source_id: "b".into(),
                items: vec![newer],
                added_count: Some(1),
                notify_titles: vec![],
            }),
        )));
        assert!(!controller.finish_load(&from_b.source_id, from_b.revision, Ok(vec![])));
        assert_eq!(controller.items[0].guid, "new");
        assert!(controller.select_source("a"));
        controller.items = vec![item("a", "new", "Another", 3, 0, "")];
        controller.selected.insert("new".into());
        let old_epoch = controller.action_epoch;
        assert!(controller.begin_action("a", "new"));
        assert!(controller.select_source("b"));
        controller.items = vec![item("b", "new", "Unrelated", 3, 0, "")];
        controller.selected.insert("new".into());
        controller.finish_action("a", "new", old_epoch, true);
        assert!(controller.selected.contains("new"));
        assert!(controller.select_source("a"));
        controller.items = vec![item("a", "new", "Another", 3, 0, "")];
        controller.selected.insert("new".into());
        let new_epoch = controller.action_epoch;
        assert!(controller.begin_action("a", "new"));
        controller.finish_action("a", "new", old_epoch, true);
        assert!(controller.selected.contains("new"));
        assert!(!controller.begin_action("a", "new"));
        controller.finish_action("a", "new", new_epoch, false);
        assert!(controller.selected.contains("new"));
        controller.mark_stale();
        assert!(controller.load_items().is_none());
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(
            true,
        )));
        let recovered = controller.load_items().ok_or("expected reconnect load")?;
        assert!(controller.finish_load(&recovered.source_id, recovered.revision, Ok(vec![])));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn directory_creation_failure_is_not_a_torrent_or_task_error() -> Result<(), serde_json::Error>
    {
        let mut snapshot = snapshot()?;
        snapshot.daemon.rss_sources[0].provider_id = crate::provider::DAV.into();
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot);
        let mut row = item("a", "guid", "File", 1, 0, "");
        row.reason = "torrent_fetch_failed".into();
        assert_eq!(
            controller.creation_failure_key(&row),
            Some("rssDirectoryTaskFailed")
        );
        assert!(controller.failed_item(&row).is_none());
        row.source_id = "b".into();
        assert_eq!(
            controller.creation_failure_key(&row),
            Some("rssReasonTorrentFetchFailed")
        );
        row.status = 1;
        assert!(controller.creation_failure_key(&row).is_none());
        assert!(controller.failed_item(&row).is_none());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn source_identity_not_polling_controls_diagnosis_lifetime() -> Result<(), serde_json::Error> {
        let mut snapshot = snapshot()?;
        snapshot.daemon.tasks.push(task(4)?);
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot);
        controller
            .items
            .push(item("a", "guid", "Linked", 1, 1, "task"));
        let target = controller
            .failed_item(&controller.items[0])
            .expect("linked");
        let sources = &mut snapshot.daemon.rss_sources;
        let requested = controller.selected_attempt();
        sources[0].last_success_at = 42;
        controller.absorb_sources(sources);
        assert_ne!(controller.selected_attempt(), requested);
        assert!(controller.still_failed(&target));
        sources[0].url = "https://example.org/replacement".into();
        controller.absorb_sources(sources);
        assert!(!controller.still_failed(&target));
        assert!(controller.items.is_empty());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn diagnosis_cannot_follow_a_replaced_task_or_item() -> Result<(), serde_json::Error> {
        let mut snapshot = snapshot()?;
        snapshot.daemon.tasks.push(task(4)?);
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot);
        let mut row = item("a", "guid", "Linked", 1, 0, "task");
        assert!(controller.failed_item(&row).is_none());
        row.status = 1;
        let target = controller.failed_item(&row).expect("failed task");
        controller.items.push(row);
        assert!(controller.still_failed(&target));
        controller.items[0].guid = "replacement".into();
        assert!(!controller.still_failed(&target));
        controller.items[0].guid = "guid".into();
        controller.apply_event(&progress(3, ""));
        assert!(!controller.still_failed(&target));
        let mut replacement = task(4)?;
        replacement.created_at = "2".into();
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::TaskChanged(replacement),
        )));
        assert!(!controller.still_failed(&target));
        let current = controller
            .failed_item(&controller.items[0])
            .expect("replacement");
        controller.mark_stale();
        assert!(!controller.still_failed(&current));
        controller.replace_snapshot(&snapshot);
        controller.apply_event(&progress(4, "deleted"));
        assert!(controller.failed_item(&controller.items[0]).is_none());
        Ok(())
    }

    #[test]
    fn downloaded_rss_flag_never_masks_actual_task_lifecycle()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut snapshot = snapshot()?;
        snapshot.daemon.tasks.push(task(1)?);
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot);
        let linked = item("a", "guid", "Linked", 1, 1, "task");
        assert_eq!(controller.status_key(&linked), "statusDownloading");
        controller.apply_event(&progress(3, ""));
        assert_eq!(controller.status_key(&linked), "statusCompleted");
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::Engine(WsServerMsg::FileMissingChanged {
                updates: vec![fluxdown_protocol::FileMissingUpdateDto {
                    task_id: "task".into(),
                    missing: true,
                }],
            }),
        )));
        assert_eq!(controller.status_key(&linked), "statusIncomplete");
        controller.apply_event(&progress(4, "broken"));
        assert_eq!(controller.status_key(&linked), "statusError");
        controller.apply_event(&progress(4, "deleted"));
        assert_eq!(controller.status_key(&linked), "rssTaskMissing");
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::TaskChanged(task(2)?),
        )));
        assert_eq!(controller.status_key(&linked), "statusPaused");
        controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
            DaemonEvent::TaskDeleted {
                task_id: "task".into(),
            },
        )));
        assert_eq!(controller.status_key(&linked), "rssTaskMissing");
        Ok(())
    }

    #[test]
    fn batched_task_facts_update_linked_item_status_like_single_events()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut snapshot = snapshot()?;
        snapshot.daemon.tasks.push(task(1)?);
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot);
        let linked = item("a", "guid", "Linked", 1, 1, "task");
        assert_eq!(controller.status_key(&linked), "statusDownloading");
        let batch = ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TasksChanged(vec![task(
            2,
        )?])));
        assert!(controller.apply_event(&batch));
        assert_eq!(controller.status_key(&linked), "statusPaused");
        // 内容未变的批次不重绘。
        assert!(!controller.apply_event(&batch));
        Ok(())
    }

    /// 任务表分页载入期间，关联任务「不在表里」不是已删除：显示载入中而不是「任务已删除」；
    /// 完整快照到达后恢复按表判定。
    #[test]
    fn missing_linked_task_is_loading_not_deleted_while_the_task_table_pages_in()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut snapshot = snapshot()?;
        snapshot.daemon.tasks.push(task(1)?);
        let mut controller = RssController::new(Arc::new(Port));
        controller.replace_snapshot(&snapshot);
        let linked = item("a", "guid", "Linked", 1, 1, "task");
        assert_eq!(controller.status_key(&linked), "statusDownloading");

        assert!(
            controller.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(
                DaemonEvent::TablesReloading {
                    tasks: Some(5_000),
                    queue: None,
                }
            )))
        );
        assert_eq!(controller.status_key(&linked), "rssTaskLoading");

        controller.replace_snapshot(&snapshot);
        assert_eq!(controller.status_key(&linked), "statusDownloading");

        let mut header = snapshot.clone();
        header.daemon.tasks.clear();
        header.daemon.task_total = Some(5_000);
        controller.replace_snapshot(&header);
        assert_eq!(controller.status_key(&linked), "rssTaskLoading");
        header.daemon.task_total = None;
        controller.replace_snapshot(&header);
        assert_eq!(controller.status_key(&linked), "rssTaskMissing");
        Ok(())
    }
}
