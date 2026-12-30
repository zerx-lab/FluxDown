//! RSS 工作区：订阅列表、条目流和批量操作。

#[cfg(target_os = "macos")]
pub(crate) mod health;

#[cfg(target_os = "macos")]
mod transfer;
#[cfg(any(target_os = "macos", test))]
mod transfer_file;

use crate::{
    RssController, RssPort,
    controller::SourceDrop,
    editor, images, items,
    provider::{
        BUILTIN_PROVIDER_ID, DAV, FOLDER, FTP, FTPS, SFTP, directory_provider,
        normalize_provider_id,
    },
    source_view::{
        RSS_VIEW_PREFS_KEY, RssViewPrefs, SourceSortDir, SourceSortKey, SourceStatusFilter,
        can_reorder_sources, visible_source_indices,
    },
    sync::{URL_FIELD, URL_NO_CREDENTIALS_ACTION, field_label},
};
use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, ApplicationErrorCode, DaemonEvent, RssItemDto, RssSourceDto,
    ServiceEvent, SyncPendingDto, WsServerMsg, method,
};
use fluxdown_ui_components::{
    BusyExt as _, BusyHold, ButtonVariant, CheckState, ControlExt as _, FillExtra, FillField,
    FillSpec, FillSubmit, FluxIcon, SidebarPanel, SidebarState, button, caption_number, check_mark,
    is_secret_field, nav_icon_color, open_fill_dialog, tabular_numbers, toast,
    toolbar_action_button, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{Pane, active_theme};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, EntityId,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement, Pixels, Render,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px, relative, uniform_list,
};
use gpui_component::{
    Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    v_flex,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// 订阅源侧栏默认宽度。
const SOURCE_COLUMN_WIDTH: f32 = 240.;
/// 订阅源侧栏可拖拽的宽度范围。
const SOURCE_COLUMN_MIN_WIDTH: f32 = 176.;
const SOURCE_COLUMN_MAX_WIDTH: f32 = 400.;
/// 条目行高下限（标题 + 元信息 + 可选过滤原因三行，默认字号下恰好 64）。
const ITEM_ROW_HEIGHT: Pixels = px(64.);
/// 条目行上下内边距：64 = sm 行高 18 + 2 × xs 行高 16 + 2 × xxs 2 + 2 × 5。
const ITEM_ROW_PADDING_Y: Pixels = px(5.);
/// 条目状态列宽（基准 px，按文字缩放）。
const STATUS_COLUMN_WIDTH: f32 = 120.;
/// 条目搜索框宽度（基准 px，按文字缩放）。
const SEARCH_WIDTH: f32 = 200.;
/// 「上次抓取 N 分钟前」的最长复查间隔（没有可显示的抓取时间，或时间点可能被新抓取改写时）。
const FETCH_AGE_RECHECK: Duration = Duration::from_secs(60);
/// 本地视图偏好写回防抖时间（参考下载页 `desktop.downloads.view`）。
const PREFS_PERSIST_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Clone)]
struct DraggedSource {
    view: EntityId,
    id: SharedString,
    name: SharedString,
}

impl Render for DraggedSource {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        h_flex()
            .max_w(px(SOURCE_COLUMN_MAX_WIDTH))
            .items_center()
            .gap(tokens.spacing.xs)
            .px(tokens.spacing.sm)
            .py(tokens.spacing.xs)
            .rounded(tokens.radius.sm)
            .border_1()
            .border_color(tokens.colors.border)
            .bg(tokens.colors.surface)
            .shadow_sm()
            .text_color(tokens.colors.surface_foreground)
            .child(Icon::new(FluxIcon::Rss).size(theme.extended().icon.md))
            .child(div().min_w_0().truncate().child(self.name.clone()))
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

/// 抓取时间相对文案：`(文案键, 数量)`。
fn fetch_age_label(age_secs: i64) -> (&'static str, i64) {
    if age_secs < 60 {
        ("rssJustNow", 0)
    } else if age_secs < 3_600 {
        ("rssMinutesAgo", age_secs / 60)
    } else if age_secs < 86_400 {
        ("rssHoursAgo", age_secs / 3_600)
    } else {
        ("rssDaysAgo", age_secs / 86_400)
    }
}

/// [`fetch_age_label`] 距下一次跨档（下一个分钟 / 小时 / 天）的时长。
fn fetch_age_changes_in(age_secs: i64) -> Duration {
    let age = age_secs.max(0);
    let unit: i64 = if age < 3_600 {
        60
    } else if age < 86_400 {
        3_600
    } else {
        86_400
    };
    Duration::from_secs(u64::try_from(unit - age % unit).unwrap_or(60))
}

/// 条目行高：三行文字随字号增长，默认字号下等于 `ITEM_ROW_HEIGHT`。
fn item_row_height(cx: &App) -> Pixels {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let text = tokens.typography.sm.line_height
        + tokens.typography.xs.line_height * 2.
        + tokens.spacing.xxs * 2.
        + ITEM_ROW_PADDING_Y * 2.;
    text.max(ITEM_ROW_HEIGHT)
}

pub struct RssView {
    translator: Entity<Translator>,
    controller: RssController,
    #[cfg(target_os = "macos")]
    diagnosis: Option<health::Diagnosis>,
    #[cfg(target_os = "macos")]
    refresh_accepted: bool,
    search: Entity<InputState>,
    /// 条目搜索框当前 placeholder；语言切换后在 render 中同步（InputState 只在构造时取一次）。
    search_placeholder: SharedString,
    /// 左栏订阅列表搜索框与当前 placeholder。
    source_search: Entity<InputState>,
    source_search_placeholder: SharedString,
    source_sort: SourceSortKey,
    source_sort_dir: SourceSortDir,
    source_filter: SourceStatusFilter,
    oldest_first: bool,
    applied_view_prefs: Option<Value>,
    prefs_loaded: bool,
    prefs_generation: u64,
    /// 手动点击的最短「进行中」保持（本机 RPC 一帧内返回时转圈也可见）。
    refresh_hold: BusyHold,
    read_hold: BusyHold,
    retry_hold: BusyHold,
    #[cfg(target_os = "macos")]
    transfer_busy: bool,
    last_error: Option<String>,
    feedback: Option<String>,
    pending_new_items: u64,
    load_error: bool,
    /// 与 shell 顶栏共享，切换页面后仍保留独立宽度与手动收起状态。
    sidebar: Entity<SidebarState>,
}

impl RssView {
    pub fn new(
        translator: Entity<Translator>,
        port: Arc<dyn RssPort>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&translator, |_, _, cx| cx.notify()).detach();
        let search_placeholder =
            SharedString::from(translator.read(cx).text("rssSearchHint").to_owned());
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(search_placeholder.clone()));
        cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let source_search_placeholder =
            SharedString::from(translator.read(cx).text("rssSourceSearchHint").to_owned());
        let source_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(source_search_placeholder.clone()));
        cx.subscribe(&source_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let sidebar = cx.new(|cx| {
            SidebarState::new(
                px(SOURCE_COLUMN_WIDTH),
                px(SOURCE_COLUMN_MIN_WIDTH)..px(SOURCE_COLUMN_MAX_WIDTH),
                cx,
            )
        });
        cx.observe(&sidebar, |_, _, cx| cx.notify()).detach();
        Self::spawn_fetch_age_ticker(cx);
        #[cfg(target_os = "macos")]
        cx.on_release(|this, cx| this.close_diagnosis(cx)).detach();
        Self {
            translator,
            controller: RssController::new(port),
            #[cfg(target_os = "macos")]
            diagnosis: None,
            #[cfg(target_os = "macos")]
            refresh_accepted: false,
            search,
            search_placeholder,
            source_search,
            source_search_placeholder,
            source_sort: SourceSortKey::default(),
            source_sort_dir: SourceSortDir::default(),
            source_filter: SourceStatusFilter::default(),
            oldest_first: false,
            applied_view_prefs: None,
            prefs_loaded: false,
            prefs_generation: 0,
            refresh_hold: BusyHold::default(),
            read_hold: BusyHold::default(),
            retry_hold: BusyHold::default(),
            #[cfg(target_os = "macos")]
            transfer_busy: false,
            last_error: None,
            feedback: None,
            pending_new_items: 0,
            load_error: false,
            sidebar,
        }
    }

    /// 「上次抓取 N 分钟前」由时钟推进，不在任何被追踪的状态里：retained 渲染只在依赖变化时
    /// 重建本视图，必须在相对时间跨档时主动 notify。视图释放后循环随 `update` 失败结束。
    fn spawn_fetch_age_ticker(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut delay = FETCH_AGE_RECHECK;
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(next) = this.update(cx, |this, cx| {
                    let now = now_unix_secs();
                    let next = this
                        .controller
                        .sources()
                        .iter()
                        .flat_map(|source| {
                            [
                                source.last_success_at,
                                source.last_fetch_at,
                                source.updated_at,
                            ]
                        })
                        .filter(|&ts| ts > 0)
                        .map(|ts| fetch_age_changes_in(now - ts))
                        .min();
                    if next.is_some() {
                        cx.notify();
                    }
                    next.map_or(FETCH_AGE_RECHECK, |next| next.min(FETCH_AGE_RECHECK))
                }) else {
                    // RSS 页已释放，结束定时刷新。
                    return;
                };
                delay = next;
            }
        })
        .detach();
    }

    /// 供 shell 顶栏与订阅源导航共享的侧栏状态。
    pub fn sidebar_state(&self) -> Entity<SidebarState> {
        self.sidebar.clone()
    }

    fn t(&self, key: &str, cx: &App) -> SharedString {
        SharedString::from(self.translator.read(cx).text(key).to_owned())
    }
    fn with(&self, key: &str, args: &[(&str, &str)], cx: &App) -> String {
        self.translator.read(cx).text_with(key, args)
    }
    fn fail(&mut self, cx: &mut Context<Self>) {
        self.last_error = Some(self.t("localServiceActionFailed", cx).to_string());
        cx.notify();
    }

    pub fn replace_snapshot(&mut self, snapshot: &AgentSnapshot, cx: &mut Context<Self>) {
        self.controller.replace_snapshot(snapshot);
        #[cfg(target_os = "macos")]
        {
            self.close_diagnosis(cx);
            self.refresh_accepted = false;
        }
        self.apply_view_prefs(snapshot.preferences.values.get(RSS_VIEW_PREFS_KEY));
        self.last_error = None;
        self.load_error = false;
        self.fetch_items(cx);
        cx.notify();
    }

    pub fn apply_event(&mut self, event: &ServiceEvent, cx: &mut Context<Self>) {
        let before = self.controller.selected_source.clone();
        #[cfg(target_os = "macos")]
        let epoch = self.controller.action_epoch;
        let changed = matches!(
            event,
            ServiceEvent::Agent(
                AgentEvent::DaemonSnapshotReplaced(_)
                    | AgentEvent::Daemon(DaemonEvent::SnapshotReplaced(_))
                    | AgentEvent::DaemonConnectionChanged(true)
                    | AgentEvent::Daemon(DaemonEvent::RssChanged { .. })
            )
        );
        let item_event = match event {
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                WsServerMsg::RssItemsChanged {
                    added_count: Some(count),
                    ..
                },
            ))) => Some(*count),
            // 旧 daemon 没有新增计数，只能对当前订阅的条目快照作差。
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                WsServerMsg::RssItemsChanged {
                    source_id, items, ..
                },
            ))) if before.as_deref() == Some(source_id) => {
                let before_items: HashSet<_> = self
                    .controller
                    .items
                    .iter()
                    .map(|item| item.guid.as_str())
                    .collect();
                Some(
                    items
                        .iter()
                        .filter(|item| !before_items.contains(item.guid.as_str()))
                        .count() as u64,
                )
            }
            _ => None,
        };
        let state_changed = self.controller.apply_event(event);
        #[cfg(target_os = "macos")]
        if state_changed {
            if matches!(event, ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                WsServerMsg::RssItemsChanged { source_id, .. }
            ))) if self.controller.selected_source.as_deref() == Some(source_id))
            {
                self.load_error = false;
            }
            self.reconcile_diagnosis(cx);
            if epoch != self.controller.action_epoch || self.controller.stale || changed {
                self.refresh_accepted = false;
            }
        }
        let prefs_changed = match event {
            ServiceEvent::Agent(AgentEvent::PreferencesChanged(preferences)) => {
                self.apply_view_prefs(preferences.values.get(RSS_VIEW_PREFS_KEY))
            }
            _ => false,
        };
        let paged_event = matches!(
            event,
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                WsServerMsg::RssItemsChanged { source_id, items, .. }
            ))) if before.as_deref() == Some(source_id) && self.controller.needs_item_reload(items)
        );
        let refetch = before != self.controller.selected_source || changed || paged_event;
        #[cfg(target_os = "macos")]
        let refetch = refetch || (!self.controller.stale && epoch != self.controller.action_epoch);
        if refetch {
            self.fetch_items(cx);
        }
        if let Some(count) = item_event.filter(|n| *n > 0) {
            self.pending_new_items += count;
        }
        // 无关事件（如其它任务的下载进度帧）不重绘，保住 retained 渲染的复用。
        if state_changed || prefs_changed || refetch || item_event.is_some_and(|count| count > 0) {
            cx.notify();
        }
    }

    fn apply_view_prefs(&mut self, value: Option<&Value>) -> bool {
        let prefs = match value {
            Some(value) if self.applied_view_prefs.as_ref() == Some(value) => return false,
            Some(value) => {
                self.applied_view_prefs = Some(value.clone());
                RssViewPrefs::from_value(value)
            }
            None if self.prefs_loaded => return false,
            None => RssViewPrefs::default(),
        };
        self.prefs_loaded = true;
        let changed = self.source_sort != prefs.source_sort
            || self.source_sort_dir != prefs.source_sort_dir
            || self.oldest_first != prefs.items_oldest_first;
        self.source_sort = prefs.source_sort;
        self.source_sort_dir = prefs.source_sort_dir;
        self.oldest_first = prefs.items_oldest_first;
        changed
    }

    fn current_view_prefs(&self) -> RssViewPrefs {
        RssViewPrefs {
            source_sort: self.source_sort,
            source_sort_dir: self.source_sort_dir,
            items_oldest_first: self.oldest_first,
        }
    }

    fn schedule_persist_prefs(&mut self, cx: &mut Context<Self>) {
        let value = self.current_view_prefs().to_value();
        self.applied_view_prefs = Some(value.clone());
        self.prefs_loaded = true;
        self.prefs_generation = self.prefs_generation.wrapping_add(1);
        let generation = self.prefs_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREFS_PERSIST_DEBOUNCE).await;
            let Ok(Some(future)) = this.update(cx, |this, _| {
                if this.prefs_generation != generation {
                    return None;
                }
                Some(this.controller.port.call(
                    method::AGENT_PREFERENCES_PATCH,
                    json!({ "values": { RSS_VIEW_PREFS_KEY: value }, "sync": false }),
                ))
            }) else {
                return;
            };
            if future.await.is_err() {
                let Ok(()) = this.update(cx, |this, _| {
                    if this.prefs_generation == generation {
                        this.applied_view_prefs = None;
                    }
                }) else {
                    return;
                };
            }
        })
        .detach();
    }

    fn set_source_sort(&mut self, sort: SourceSortKey, cx: &mut Context<Self>) {
        if self.source_sort == sort {
            if sort.supports_direction() {
                self.toggle_source_sort_dir(cx);
            }
            return;
        }
        self.source_sort = sort;
        self.source_sort_dir = sort.default_dir();
        self.schedule_persist_prefs(cx);
        cx.notify();
    }

    fn set_source_sort_dir(&mut self, dir: SourceSortDir, cx: &mut Context<Self>) {
        if self.source_sort_dir == dir || !self.source_sort.supports_direction() {
            return;
        }
        self.source_sort_dir = dir;
        self.schedule_persist_prefs(cx);
        cx.notify();
    }

    fn toggle_source_sort_dir(&mut self, cx: &mut Context<Self>) {
        let next = match self.source_sort_dir {
            SourceSortDir::Asc => SourceSortDir::Desc,
            SourceSortDir::Desc => SourceSortDir::Asc,
        };
        self.set_source_sort_dir(next, cx);
    }

    fn set_source_filter(&mut self, filter: SourceStatusFilter, cx: &mut Context<Self>) {
        if self.source_filter == filter {
            return;
        }
        self.source_filter = filter;
        cx.notify();
    }

    fn clear_source_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.source_filter = SourceStatusFilter::All;
        if !self.source_search.read(cx).value().is_empty() {
            self.source_search.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        cx.notify();
    }

    pub fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.controller.mark_stale();
        #[cfg(target_os = "macos")]
        {
            self.close_diagnosis(cx);
            self.refresh_accepted = false;
        }
        self.last_error = Some(self.t("localServiceDisconnected", cx).to_string());
        cx.notify();
    }

    fn fetch_items(&mut self, cx: &mut Context<Self>) {
        let Some(load) = self.controller.load_items() else {
            return;
        };
        self.load_error = false;
        let port = self.controller.port.clone();
        cx.spawn(async move |view, cx| {
            let result = items::load(port.as_ref(), &load.source_id, || {
                view.update(cx, |this, _| this.controller.revision == load.revision)
                    .unwrap_or(false)
            })
            .await;

            let Ok(()) = view.update(cx, |this, cx| {
                let current = this.controller.selected_source.as_deref() == Some(&load.source_id)
                    && this.controller.revision == load.revision;
                if current {
                    this.last_error = None;
                    if !this
                        .controller
                        .finish_load(&load.source_id, load.revision, result)
                    {
                        this.load_error = true;
                        this.fail(cx);
                    }
                    #[cfg(target_os = "macos")]
                    this.reconcile_diagnosis(cx);
                    cx.notify();
                }
            }) else {
                // 订阅视图已释放，结束回调，不再提交后续操作。
                return;
            };
        })
        .detach();
    }

    fn open_editor(
        &self,
        source: Option<RssSourceDto>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.controller.stale
            && !source.as_ref().is_some_and(|source| {
                self.controller.disabling.as_deref() == Some(source.source_id.as_str())
            })
        {
            editor::open_editor(
                self.translator.clone(),
                self.controller.port.clone(),
                source,
                editor::HostData {
                    queues: self.controller.queues.clone(),
                    default_dir: self.controller.default_save_dir().to_owned(),
                    plugins: self.controller.plugins.clone(),
                },
                window,
                cx,
            );
        }
    }

    fn reorder_sources(
        &mut self,
        source_id: &str,
        target_id: &str,
        drop: SourceDrop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(future) = self.controller.reorder_sources(source_id, target_id, drop) else {
            return;
        };
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = future.await;
            let Ok(()) = view.update_in(cx, |this, window, cx| {
                this.controller.finish_reorder_sources();
                if result.is_err() {
                    window
                        .push_notification(toast::error(this.t("rssReorderSourcesFailed", cx)), cx);
                }
                cx.notify();
            }) else {
                // 窗口已关闭，结束排序回调。
                return;
            };
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.controller.stale || self.controller.refresh_busy {
            return;
        }
        let Some(id) = self.controller.selected_source.clone() else {
            return;
        };
        self.controller.refresh_busy = true;
        let epoch = self.controller.action_epoch;
        let future = self.controller.refresh(id.clone());
        #[cfg(target_os = "macos")]
        let attempt = self.controller.selected_attempt();
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = future.await;

            let Ok(()) = view.update(cx, |this, cx| {
                if this.controller.action_epoch != epoch
                    || this.controller.selected_source.as_deref() != Some(&id)
                {
                    return;
                }
                this.controller.refresh_busy = false;
                match &result {
                    // daemon 对「已在抓取」与「订阅不存在」都回 NotFound：前者不是故障，
                    // 后者会由 RssChanged 事件移除该源，这里都不报连接失败，只刷新条目。
                    Err(error) if error.code == ApplicationErrorCode::NotFound => {
                        this.fetch_items(cx);
                    }
                    Err(_) => this.fail(cx),
                    Ok(_) => {
                        #[cfg(target_os = "macos")]
                        {
                            this.refresh_accepted =
                                attempt.is_some() && this.controller.selected_attempt() == attempt;
                        }
                        this.fetch_items(cx);
                    }
                }
                cx.notify();
            }) else {
                // 订阅视图已释放，结束回调，不再提交后续操作。
                return;
            };
        })
        .detach();
    }

    fn read_all(&mut self, cx: &mut Context<Self>) {
        if self.controller.stale || self.controller.read_busy {
            return;
        }
        let Some(id) = self.controller.selected_source.clone() else {
            return;
        };
        self.controller.read_busy = true;
        let epoch = self.controller.action_epoch;
        let future = self.controller.read_all(&id);
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = future.await;

            let Ok(()) = view.update(cx, |this, cx| {
                if this.controller.action_epoch != epoch
                    || this.controller.selected_source.as_deref() != Some(&id)
                {
                    return;
                }
                this.controller.read_busy = false;
                if result.is_err() {
                    this.fail(cx);
                } else {
                    this.fetch_items(cx);
                }
                cx.notify();
            }) else {
                // 订阅视图已释放，结束回调，不再提交后续操作。
                return;
            };
        })
        .detach();
    }

    fn act(&mut self, mut guids: Vec<String>, action: &'static str, cx: &mut Context<Self>) {
        let Some(source_id) = self.controller.selected_source.clone() else {
            return;
        };
        self.controller.begin_actions(&source_id, &mut guids);
        if guids.is_empty() {
            return;
        }
        let epoch = self.controller.action_epoch;
        let port = self.controller.port.clone();
        self.last_error = None;
        self.feedback = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let mut done = 0;
            let mut failed = 0;
            for batch in items::batches(&guids, action) {
                let accepted = items::act(port.as_ref(), &source_id, action, batch).await;
                done += accepted;
                failed += batch.len() - accepted;

                let Ok(true) = view.update(cx, |this, cx| {
                    if this.controller.action_epoch != epoch {
                        return false;
                    }
                    // A partial receipt doesn't identify which rows failed.
                    for guid in batch {
                        this.controller.finish_action(
                            &source_id,
                            guid,
                            epoch,
                            accepted == batch.len(),
                        );
                    }
                    cx.notify();
                    true
                }) else {
                    // 订阅视图已释放，结束回调，不再提交后续操作。
                    return;
                };
            }

            let Ok(()) = view.update(cx, |this, cx| {
                if this.controller.action_epoch == epoch
                    && this.controller.selected_source.as_deref() == Some(&source_id)
                {
                    if failed > 0 {
                        this.fail(cx);
                    }
                    this.feedback = Some(if done == 1 && failed == 0 && action == "download" {
                        this.t("rssTaskCreated", cx).to_string()
                    } else {
                        this.with(
                            "rssBatchResult",
                            &[("done", &done.to_string()), ("failed", &failed.to_string())],
                            cx,
                        )
                    });
                    if done > 0 {
                        this.fetch_items(cx);
                    }
                }
                cx.notify();
            }) else {
                // 订阅视图已释放，结束回调，不再提交后续操作。
                return;
            };
        })
        .detach();
    }

    fn confirm_download_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let Some(source_id) = self.controller.selected_source.clone() else {
            return;
        };
        let guids: HashSet<_> = self
            .controller
            .bulk_download_candidates(&query, self.oldest_first)
            .map(str::to_owned)
            .collect();
        if guids.is_empty() || self.controller.stale || self.controller.loading {
            return;
        }
        let count = guids.len().to_string();
        let title = self.t("rssDownloadAllEligible", cx);
        let description = SharedString::from(self.with(
            "rssDownloadAllEligibleConfirm",
            &[("count", &count)],
            cx,
        ));
        let cancel = self.t("cancel", cx);
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            let query = query.clone();
            let source_id = source_id.clone();
            let guids = guids.clone();
            alert
                .title(fluxdown_ui_components::dialog_title(title.clone(), cx))
                .description(description.clone())
                .footer(fluxdown_ui_components::dialog_footer(
                    Some(cancel.clone()),
                    title.clone(),
                    fluxdown_ui_components::DialogIntent::Confirm,
                    cx,
                ))
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| {
                        let current_query = this.search.read(cx).value().trim().to_lowercase();
                        let eligible = (current_query == query)
                            .then(|| {
                                this.controller.confirmed_bulk_download(
                                    &source_id,
                                    &query,
                                    this.oldest_first,
                                    &guids,
                                )
                            })
                            .flatten();
                        if let Some(eligible) = eligible {
                            this.act(eligible, "download", cx);
                        } else {
                            window.push_notification(
                                toast::warning(this.t("rssDownloadAllEligibleChanged", cx)),
                                cx,
                            );
                        }
                        true
                    })
                    .unwrap_or(true)
                })
        });
    }

    fn disable_source(&mut self, id: &str, updated_at: i64, cx: &mut Context<Self>) {
        let Some((epoch, future)) = self.controller.begin_disable(id, updated_at) else {
            return;
        };
        self.last_error = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = future.await;
            let Ok(()) = view.update(cx, |this, cx| {
                if this.controller.finish_disable(epoch, updated_at)
                    && !result.is_ok_and(|value| value.get("ok") == Some(&Value::Bool(true)))
                {
                    this.fail(cx);
                }
                cx.notify();
            }) else {
                // 订阅视图已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn confirm_delete(
        &mut self,
        source: RssSourceDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.controller.stale
            || self.controller.delete_busy
            || self.controller.disabling.is_some()
        {
            return;
        }
        let title = self.t("rssDeleteSource", cx);
        let name = display_name(&source);
        let description =
            SharedString::from(self.with("rssDeleteConfirmDesc", &[("name", &name)], cx));
        let cancel = self.t("cancel", cx);
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            let source_id = source.source_id.clone();
            alert
                .title(fluxdown_ui_components::dialog_title(title.clone(), cx))
                .description(description.clone())
                .footer(fluxdown_ui_components::dialog_footer(
                    Some(cancel.clone()),
                    title.clone(),
                    fluxdown_ui_components::DialogIntent::Destructive,
                    cx,
                ))
                .on_ok(move |_, _, cx| {
                    // 已释放或不可提交的订阅页不能让确认框报告成功。
                    view.update(cx, |this, cx| {
                        if this.controller.stale
                            || this.controller.delete_busy
                            || this.controller.disabling.is_some()
                        {
                            return false;
                        }
                        this.controller.delete_busy = true;
                        let future = this.controller.delete(source_id.clone());
                        cx.spawn(async move |view, cx| {
                            let result = future.await;
                            let Ok(()) = view.update(cx, |this, cx| {
                                this.controller.delete_busy = false;
                                if result.is_err() {
                                    this.fail(cx);
                                }
                                cx.notify();
                            }) else {
                                // 订阅页已释放，停止回写删除结果。
                                return;
                            };
                        })
                        .detach();
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                })
        });
    }
}

fn source_icon(source: &RssSourceDto) -> FluxIcon {
    match source.provider_id.as_str() {
        FOLDER => FluxIcon::FolderOpen,
        FTP | DAV | SFTP | FTPS => FluxIcon::Globe,
        _ => FluxIcon::Rss,
    }
}

fn display_name(source: &RssSourceDto) -> String {
    if source.name.trim().is_empty() {
        source.url.clone()
    } else {
        source.name.clone()
    }
}

fn date_text(timestamp: i64) -> String {
    if timestamp <= 0 {
        return String::new();
    }
    // UTC civil date from Unix days, without a dependency solely for list-row formatting.
    let days = timestamp.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    let hours = timestamp.rem_euclid(86_400) / 3_600;
    let minutes = timestamp.rem_euclid(3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02} UTC")
}

fn bytes_text(bytes: i64) -> String {
    if bytes <= 0 {
        return String::new();
    }
    fluxdown_ui_components::size_units::format_bytes(bytes as u64, 4)
}

impl RssView {
    fn status_line(&self, source: &RssSourceDto, cx: &App) -> String {
        let interval = if source.interval_minutes > 0 {
            source.interval_minutes
        } else {
            30
        };
        let mut parts = Vec::with_capacity(6);
        let provider = normalize_provider_id(&source.provider_id);
        let label = match provider {
            FOLDER => "rssFolderAuthorized",
            FTP => "rssSourceFtp",
            DAV if source
                .url
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("davs:")) =>
            {
                "rssSourceDavs"
            }
            DAV => "rssSourceDav",
            SFTP => "rssSourceSftp",
            FTPS => "rssSourceFtps",
            BUILTIN_PROVIDER_ID => "rssSourceFeed",
            _ => "rssSourcePlugin",
        };
        if !source.enabled {
            parts.push(self.t("rssSourceDisabled", cx).to_string());
        }
        parts.push(self.t(label, cx).to_string());
        if self.source_sort == SourceSortKey::UpdatedAt {
            if source.updated_at > 0 {
                let (key, n) = fetch_age_label(now_unix_secs().saturating_sub(source.updated_at));
                let when = self.with(key, &[("n", &n.to_string())], cx);
                parts.push(self.with("rssUpdatedAt", &[("when", &when)], cx));
            } else {
                parts.push(self.t("rssUpdatedNever", cx).to_string());
            }
        }
        if source.enabled
            && provider == FOLDER
            && serde_json::from_str::<Value>(&source.provider_config)
                .is_ok_and(|config| config.get("watch").and_then(Value::as_bool) == Some(true))
        {
            parts.push(self.t("rssWatch", cx).to_string());
        } else if source.enabled {
            parts.push(self.with("rssEveryMinutes", &[("n", &interval.to_string())], cx));
        }
        if self.controller.refresh_busy
            && self.controller.selected_source.as_deref() == Some(&source.source_id)
        {
            parts.push(self.t("rssRefreshing", cx).to_string());
        } else if !source.last_error.is_empty() {
            if self.source_sort == SourceSortKey::LastFetchAt && source.last_fetch_at > 0 {
                let (key, n) =
                    fetch_age_label(now_unix_secs().saturating_sub(source.last_fetch_at));
                let when = self.with(key, &[("n", &n.to_string())], cx);
                parts.push(self.with("rssLastFetch", &[("when", &when)], cx));
            }
            parts.push(self.with(
                "rssFailedTimes",
                &[("n", &source.fail_count.to_string())],
                cx,
            ));
            #[cfg(target_os = "macos")]
            parts.push(self.source_guidance(source, false, cx));
            #[cfg(not(target_os = "macos"))]
            parts.push(if provider == FOLDER {
                self.t(editor::folder_error_key(&source.last_error), cx)
                    .to_string()
            } else if directory_provider(provider) {
                self.t(editor::remote_error_key(&source.last_error), cx)
                    .to_string()
            } else {
                source.last_error.clone()
            });
        } else if source.last_success_at > 0 {
            let (key, n) = fetch_age_label(now_unix_secs().saturating_sub(source.last_success_at));
            let when = self.with(key, &[("n", &n.to_string())], cx);
            parts.push(self.with("rssLastFetch", &[("when", &when)], cx));
        } else {
            parts.push(self.t("rssNeverFetched", cx).to_string());
        }
        if source.enabled {
            let mode = if source.auto_download {
                "rssAutoDownloadOn"
            } else {
                "rssCollectMode"
            };
            parts.push(self.t(mode, cx).to_string());
        }
        parts.join(" · ")
    }

    /// 同步状态变过后重新拉取范围树与待处理项（已同步标记、待补填草稿）。
    fn ensure_sync(&mut self, cx: &mut Context<Self>) {
        if !self.controller.sync.needs_load(self.controller.stale) {
            return;
        }
        let stamp = self.controller.sync.begin_load();
        let scope = self
            .controller
            .port
            .call(method::AGENT_SYNC_SCOPE, json!({}));
        let pending = self
            .controller
            .port
            .call(method::AGENT_SYNC_PENDING, json!({}));
        cx.spawn(async move |this, cx| {
            let scope = scope.await;
            let pending = pending.await;
            let Ok(()) = this.update(cx, |this, cx| {
                this.controller.sync.absorb(stamp, scope, pending);
                cx.notify();
            }) else {
                // 订阅视图已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    /// 已同步订阅的悬停提示：「已同步」+ 最近改动它的设备。
    fn synced_tooltip(&self, source_id: &str, cx: &App) -> Option<SharedString> {
        let member = self
            .controller
            .sync
            .member(source_id)
            .filter(|member| member.synced)?;
        let label = self.t("syncBadgeSynced", cx);
        Some(match member.last_device.as_deref() {
            Some(device) => SharedString::from(format!(
                "{label} · {}",
                self.with("syncPendingFrom", &[("device", device)], cx)
            )),
            None => label,
        })
    }

    /// 其他设备新增、本机缺凭据的订阅：侧栏占位行，点「补填」打开表单。
    fn render_draft(
        &self,
        draft: SyncPendingDto,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let colors = tokens.colors;
        let hint = self.t("syncDraftRowHint", cx);
        let hint = match draft.source_device.as_deref() {
            Some(device) => SharedString::from(format!(
                "{hint} · {}",
                self.with("syncPendingFrom", &[("device", device)], cx)
            )),
            None => hint,
        };
        let tooltip = hint.clone();
        let stale = self.controller.stale;
        let fill_label = self.t("syncPendingFill", cx);
        let id = draft.id.clone();
        let label = SharedString::from(draft.label.clone());
        h_flex()
            .id(SharedString::from(format!("rss-draft-{id}")))
            .w_full()
            .items_center()
            .gap(tokens.spacing.sm)
            .px(tokens.spacing.sm)
            .py(tokens.spacing.xs + tokens.spacing.xxs)
            .child(
                Icon::new(FluxIcon::Rss)
                    .size(extended.icon.lg)
                    .text_color(colors.muted_foreground),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .text_color(colors.muted_foreground)
                            .child(label),
                    )
                    .child(
                        meta_text(cx)
                            .id(SharedString::from(format!("rss-draft-hint-{id}")))
                            .truncate()
                            .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
                            .child(hint),
                    ),
            )
            .child(
                button(
                    SharedString::from(format!("rss-draft-fill-{id}")),
                    fill_label,
                    ButtonVariant::Secondary,
                    cx,
                )
                .disabled(stale)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_sync_fill(&draft, window, cx);
                })),
            )
    }

    /// 补填待处理订阅的凭据：提交即 `agent.sync.acceptPending`，成功后订阅由 agent 创建。
    fn open_sync_fill(&self, draft: &SyncPendingDto, window: &mut Window, cx: &mut Context<Self>) {
        if self.controller.stale {
            return;
        }
        let translator = self.translator.read(cx).clone();
        let text = |key: &str| SharedString::from(translator.text(key).to_owned());
        let fields = draft
            .missing_fields
            .iter()
            .map(|name| FillField {
                name: name.clone(),
                label: field_label(&translator, name),
                secret: is_secret_field(name),
                value: draft
                    .fields
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
            .collect();
        // 缺的就是地址时可声明「地址不含凭据」：agent 以补填的地址创建订阅并随订阅同步它。
        let extra = draft
            .missing_fields
            .iter()
            .any(|name| name == URL_FIELD)
            .then(|| FillExtra {
                label: text("syncPendingUrlNoCredentials"),
                action: URL_NO_CREDENTIALS_ACTION,
                requires: URL_FIELD.to_owned(),
            });
        let port = self.controller.port.clone();
        let id = draft.id.clone();
        let submit_translator = translator.clone();
        let submit: FillSubmit = Rc::new(move |values, action, _| {
            let mut params = json!({ "id": id, "values": values });
            if let Some(action) = action {
                params["action"] = json!(action);
            }
            let future = port.call(method::AGENT_SYNC_ACCEPT_PENDING, params);
            let translator = submit_translator.clone();
            Box::pin(async move {
                future
                    .await
                    .map(|_| ())
                    .map_err(|error| SharedString::from(editor::rpc_error(&translator, &error)))
            })
        });
        open_fill_dialog(
            FillSpec {
                title: text("syncPendingCredentials"),
                hint: SharedString::from(draft.label.clone()),
                fields,
                cancel: text("cancel"),
                confirm: text("confirm"),
                extra,
                submit,
            },
            window,
            cx,
        );
    }

    fn source_drop_zone(
        id: SharedString,
        neighbor: Option<&RssSourceDto>,
        drop: SourceDrop,
        accent: Hsla,
        cx: &Context<Self>,
    ) -> Div {
        let view = cx.entity_id();
        let neighbor = neighbor.map(|source| SharedString::from(source.source_id.as_str()));
        let target = id.clone();
        div()
            .absolute()
            .left_0()
            .right_0()
            .h(relative(0.5))
            .map(|zone| match drop {
                SourceDrop::Before => zone.top_0(),
                SourceDrop::After => zone.bottom_0(),
            })
            .drag_over::<DraggedSource>(move |style, drag, _, _| {
                if drag.view != view || drag.id == target || neighbor.as_ref() == Some(&drag.id) {
                    return style;
                }
                let style = style.border_color(accent);
                match drop {
                    SourceDrop::Before => style.border_t_2(),
                    SourceDrop::After => style.border_b_2(),
                }
            })
            .on_drop(cx.listener(move |this, drag: &DraggedSource, window, cx| {
                if drag.view == view {
                    this.reorder_sources(drag.id.as_ref(), id.as_ref(), drop, window, cx);
                }
            }))
    }

    fn source_menu(
        source_id: Option<SharedString>,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let view = cx.weak_entity();
        move |menu, window, cx| {
            let Some(view) = view.upgrade() else {
                return menu;
            };
            let this = view.read(cx);
            let stale = this.controller.stale;
            let menu = menu.item(
                PopupMenuItem::new(this.t("rssAddSource", cx))
                    .icon(FluxIcon::Plus)
                    .disabled(stale)
                    .on_click(window.listener_for(&view, |this, _, window, cx| {
                        this.open_editor(None, window, cx);
                    })),
            );
            let Some(id) = source_id.as_ref() else {
                #[cfg(target_os = "macos")]
                let menu = Self::transfer_menu(menu, &view, window, cx);
                return menu;
            };
            let for_source =
                |action: fn(&mut Self, RssSourceDto, &mut Window, &mut Context<Self>)| {
                    let id = id.clone();
                    window.listener_for(&view, move |this, _, window, cx| {
                        if let Some(source) = this
                            .controller
                            .sources
                            .iter()
                            .find(|s| s.source_id == id.as_ref())
                        {
                            action(this, source.clone(), window, cx);
                        }
                    })
                };
            let disabling = this.controller.disabling.as_deref();
            let busy = stale || this.controller.delete_busy || disabling.is_some();
            let mut menu = menu.item(
                PopupMenuItem::new(this.t("rssManageTitle", cx))
                    .icon(FluxIcon::Settings)
                    .disabled(stale || disabling == Some(id.as_ref()))
                    .on_click(for_source(|this, source, window, cx| {
                        this.open_editor(Some(source), window, cx);
                    })),
            );
            if let Some(source) = this
                .controller
                .sources
                .iter()
                .find(|s| s.source_id == id.as_ref() && s.enabled)
            {
                let id = id.clone();
                let updated_at = source.updated_at;
                menu = menu.item(
                    PopupMenuItem::new(this.t("rssDisableSource", cx))
                        .icon(FluxIcon::Power)
                        .disabled(busy)
                        .on_click(window.listener_for(&view, move |this, _, _, cx| {
                            this.disable_source(id.as_ref(), updated_at, cx);
                        })),
                );
            }
            menu.separator().item(
                PopupMenuItem::new(this.t("rssDeleteSource", cx))
                    .icon(FluxIcon::Trash2)
                    .danger()
                    .disabled(busy)
                    .on_click(for_source(Self::confirm_delete)),
            )
        }
    }

    fn render_source(
        &self,
        index: usize,
        source: &RssSourceDto,
        allow_reorder: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let colors = tokens.colors;
        let selected = self.controller.selected_source.as_deref() == Some(&source.source_id);
        let unhealthy = !source.last_error.is_empty();
        let name = SharedString::from(display_name(source));
        let status = self.status_line(source, cx);
        let id = SharedString::from(source.source_id.as_str());
        let selected_id = id.clone();
        let show_grip = allow_reorder;
        let draggable = show_grip && !self.controller.stale && !self.controller.reorder_busy;
        let count = source.unread_count;
        let unread =
            SharedString::from(self.with("rssUnreadCount", &[("n", &count.to_string())], cx));
        let badge_id = SharedString::from(format!("rss-unread-{id}"));
        let synced_id = SharedString::from(format!("rss-synced-{id}"));
        let synced = if directory_provider(&source.provider_id) {
            None
        } else {
            self.synced_tooltip(&source.source_id, cx)
        };
        let (background, hover) = if selected {
            (extended.colors.nav_selected, extended.colors.nav_selected)
        } else {
            (
                transparent(extended.colors.nav_hover),
                extended.colors.nav_hover,
            )
        };
        div()
            .id(SharedString::from(format!("rss-source-{id}")))
            .relative()
            .flex_none()
            .w_full()
            .px(tokens.spacing.sm)
            .py(tokens.spacing.xs + tokens.spacing.xxs)
            .rounded(tokens.radius.md)
            .cursor_pointer()
            .bg(background)
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if this.controller.select_source(selected_id.as_ref()) {
                    #[cfg(target_os = "macos")]
                    {
                        this.close_diagnosis(cx);
                        this.refresh_accepted = false;
                    }
                    this.fetch_items(cx);
                    cx.notify();
                }
            }))
            .child(
                h_flex()
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .when(show_grip, |row| {
                        let hint = self.t("rssReorderSourceHint", cx);
                        row.child(
                            div()
                                .id(SharedString::from(format!("rss-source-grip-{id}")))
                                .flex_none()
                                .rounded(tokens.radius.sm)
                                .py(tokens.spacing.xxs)
                                .text_color(extended.colors.text_tertiary)
                                .when(draggable, |grip| {
                                    grip.cursor_grab()
                                        .hover(|style| style.text_color(colors.foreground))
                                        .aria_label(hint.clone())
                                        .tooltip(move |window, cx| {
                                            tooltip_view(hint.clone(), window, cx)
                                        })
                                        .on_drag(
                                            DraggedSource {
                                                view: cx.entity_id(),
                                                id: id.clone(),
                                                name: name.clone(),
                                            },
                                            |drag, _, _, cx| cx.new(|_| drag.clone()),
                                        )
                                })
                                .child(Icon::new(FluxIcon::GripVertical).size(extended.icon.sm)),
                        )
                    })
                    .child(
                        Icon::new(source_icon(source))
                            .size(extended.icon.lg)
                            .text_color(if unhealthy {
                                colors.destructive
                            } else {
                                nav_icon_color(selected, cx)
                            }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(tokens.typography.sm.size)
                                    .line_height(tokens.typography.sm.line_height)
                                    .text_color(if selected {
                                        extended.colors.nav_selected_foreground
                                    } else {
                                        colors.muted_foreground
                                    })
                                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                                    .child(name),
                            )
                            .child(
                                meta_text(cx)
                                    .truncate()
                                    .when(unhealthy, |this| this.text_color(colors.destructive))
                                    .child(status),
                            ),
                    )
                    .when(count > 0, |row| {
                        row.child(
                            div()
                                .id(badge_id)
                                .flex_none()
                                .tooltip(move |window, cx| tooltip_view(unread.clone(), window, cx))
                                .child(caption_number(count.to_string(), cx)),
                        )
                    })
                    .when_some(synced, |row, tooltip| {
                        row.child(
                            div()
                                .id(synced_id)
                                .flex_none()
                                .tooltip(move |window, cx| {
                                    tooltip_view(tooltip.clone(), window, cx)
                                })
                                .child(
                                    Icon::new(FluxIcon::Cloud)
                                        .size(extended.icon.sm)
                                        .text_color(extended.colors.text_tertiary),
                                ),
                        )
                    }),
            )
            .when(draggable, |row| {
                let sources = &self.controller.sources;
                let accent = extended.colors.drag_border;
                row.child(Self::source_drop_zone(
                    id.clone(),
                    index.checked_sub(1).and_then(|index| sources.get(index)),
                    SourceDrop::Before,
                    accent,
                    cx,
                ))
                .child(Self::source_drop_zone(
                    id.clone(),
                    sources.get(index + 1),
                    SourceDrop::After,
                    accent,
                    cx,
                ))
            })
            .context_menu(Self::source_menu(Some(id), cx))
    }

    fn render_item(&self, item: RssItemDto, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let status_width = theme.text_extent(STATUS_COLUMN_WIDTH);
        let row_height = item_row_height(cx);
        let extended = theme.extended().clone();
        let colors = tokens.colors;
        let guid = item.guid.clone();
        let source_id = item.source_id.clone();
        let busy = self
            .controller
            .busy
            .contains(&format!("{source_id}\0{guid}"));
        let selected = self.controller.selected.contains(&guid);
        let can_act = !self.controller.stale && !busy;
        let title = SharedString::from(item.title.clone());
        let status = self.t(self.controller.status_key(&item), cx);
        let reason_key = match item.reason.as_str() {
            "not_included" => Some("rssReasonNotIncluded"),
            "excluded" => Some("rssReasonExcluded"),
            "too_small" => Some("rssReasonTooSmall"),
            "too_large" => Some("rssReasonTooLarge"),
            "dup_episode" => Some("rssReasonDupEpisode"),
            #[cfg(target_os = "macos")]
            "torrent_fetch_failed" => self.controller.creation_failure_key(&item),
            #[cfg(not(target_os = "macos"))]
            "torrent_fetch_failed" => Some("rssReasonTorrentFetchFailed"),
            _ => None,
        };
        let date = date_text(item.pub_date);
        let size = bytes_text(item.enclosure_length);
        let label = self.t(
            if busy {
                "rssActionPreparing"
            } else if item.status == 1 {
                "rssActionRedownload"
            } else {
                "rssActionDownload"
            },
            cx,
        );
        let can_ignore = item.status == 0;
        let task_missing = item.status == 1
            && !self.controller.tasks_loading
            && self.controller.task_status(&item).is_none();
        let group = SharedString::from(format!("rss-item-{source_id}-{guid}"));
        let status_id = SharedString::from(format!("rss-status-{source_id}-{guid}"));
        let tone = task_missing.then_some(colors.destructive);
        #[cfg(target_os = "macos")]
        let badge = self.diagnostic_badge(status_id, status, tone, &item, cx);
        #[cfg(not(target_os = "macos"))]
        let badge = status_badge(status_id, status, tone, cx);
        let mut meta = Vec::new();
        if !date.is_empty() {
            meta.push(format!("{} · {date}", self.t("rssPublishedAt", cx)));
        }
        if !size.is_empty() {
            meta.push(size);
        }
        h_flex()
            .group(group.clone())
            .w_full()
            .h(row_height)
            .flex_none()
            .items_center()
            .gap(tokens.spacing.md)
            .px(tokens.spacing.lg)
            .map(|row| {
                if selected {
                    row.bg(colors.accent)
                } else {
                    row.hover(move |style| style.bg(extended.colors.row_hover))
                }
            })
            .child(
                div()
                    .id(SharedString::from(format!("rss-select-{source_id}-{guid}")))
                    .flex_none()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.controller.selected.remove(&guid) {
                            this.controller.selected.insert(guid.clone());
                        }
                        cx.notify();
                    }))
                    .child(check_mark(
                        if selected {
                            CheckState::Checked
                        } else {
                            CheckState::Unchecked
                        },
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "rss-title-{}-{}",
                                item.source_id, item.guid
                            )))
                            .w_full()
                            .truncate()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .text_color(colors.foreground)
                            .tooltip(move |window, cx| tooltip_view(title.clone(), window, cx))
                            .child(item.title.clone()),
                    )
                    .when(!meta.is_empty(), |column| {
                        column.child(
                            meta_text(cx)
                                .truncate()
                                .font_features(tabular_numbers())
                                .child(meta.join(" · ")),
                        )
                    })
                    .when_some(reason_key, |column, key| {
                        column.child(meta_text(cx).truncate().child(self.t(key, cx)))
                    }),
            )
            .child(
                // 状态列固定宽度，徽标靠左贴近条目内容；文字被截断时悬停看全文。
                h_flex().w(status_width).flex_none().min_w_0().child(badge),
            )
            .when(item.image_count > 0, |row| {
                let label = self.t("rssViewImages", cx);
                let source_id = item.source_id.clone();
                let guid = item.guid.clone();
                let count = item.image_count;
                row.child(
                    Button::new(SharedString::from(format!("rss-images-{source_id}-{guid}")))
                        .ghost()
                        .icon(Icon::new(FluxIcon::Image))
                        .tooltip(label)
                        .control(cx)
                        .disabled(self.controller.stale)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !this.controller.stale {
                                images::open(
                                    this.translator.clone(),
                                    this.controller.port.clone(),
                                    &source_id,
                                    &guid,
                                    count,
                                    window,
                                    cx,
                                );
                            }
                        })),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .justify_end()
                    .gap(tokens.spacing.xxs)
                    // 行操作悬停时出现；选中或处理中时常显，保证状态可见。
                    .when(!selected && !busy, |actions| {
                        actions
                            .opacity(0.)
                            .group_hover(group, |style| style.opacity(1.))
                    })
                    .child(
                        Button::new(SharedString::from(format!(
                            "rss-download-{}-{}",
                            item.source_id, item.guid
                        )))
                        .ghost()
                        .label(label)
                        .control(cx)
                        .disabled(!can_act)
                        .on_click(cx.listener({
                            let guid = item.guid.clone();
                            move |this, _, _, cx| this.act(vec![guid.clone()], "download", cx)
                        })),
                    )
                    .when(can_ignore, |row| {
                        row.child(
                            Button::new(SharedString::from(format!(
                                "rss-ignore-{}-{}",
                                item.source_id, item.guid
                            )))
                            .ghost()
                            .label(self.t("rssActionIgnore", cx))
                            .control(cx)
                            .disabled(!can_act)
                            .on_click(cx.listener({
                                let guid = item.guid.clone();
                                move |this, _, _, cx| this.act(vec![guid.clone()], "ignore", cx)
                            })),
                        )
                    }),
            )
    }

    /// 空状态：32px 图标 + 标题 sm MEDIUM + 说明 xs 二级文字，居中。
    fn render_empty(
        &self,
        icon: FluxIcon,
        icon_color: Option<Hsla>,
        title: SharedString,
        description: Option<SharedString>,
        cx: &App,
    ) -> Div {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(tokens.spacing.sm)
            .px(tokens.spacing.xl)
            .child(
                Icon::new(icon)
                    .size(px(32.))
                    .text_color(icon_color.unwrap_or(theme.extended().colors.text_tertiary)),
            )
            .child(
                div()
                    .text_size(tokens.typography.sm.size)
                    .line_height(tokens.typography.sm.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.colors.foreground)
                    .child(title),
            )
            .when_some(description, |this, description| {
                this.child(
                    div()
                        .text_size(tokens.typography.xs.size)
                        .line_height(tokens.typography.xs.line_height)
                        .text_center()
                        .text_color(tokens.colors.muted_foreground)
                        .child(description),
                )
            })
    }

    fn render_empty_keys(&self, title: &str, description: &str, cx: &App) -> Div {
        self.render_empty(
            FluxIcon::Rss,
            None,
            self.t(title, cx),
            Some(self.t(description, cx)),
            cx,
        )
    }

    /// 工具按钮图标；进行中时换成同尺寸 spinner（toolbar_action_button 本身没有 loading）。
    fn tool_icon(icon: FluxIcon, busy: bool, cx: &App) -> AnyElement {
        let icon_size = active_theme(cx).extended().icon.md;
        if busy {
            Spinner::new().with_size(icon_size).into_any_element()
        } else {
            Icon::new(icon).size(icon_size).into_any_element()
        }
    }

    /// 面板头工具按钮（chrome 风格图标按钮 + 悬浮提示）。
    fn tool_button(
        id: &'static str,
        label: SharedString,
        icon: AnyElement,
        destructive: bool,
        disabled: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tooltip = label.clone();
        div()
            .id(SharedString::from(format!("{id}-tooltip")))
            .flex_none()
            .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
            .child(
                toolbar_action_button(id, label, icon, destructive, disabled, cx)
                    .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx))),
            )
            .into_any_element()
    }

    fn render_source_sort_filter_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let colors = theme.tokens().colors;
        let view = cx.entity();
        let current_sort = self.source_sort;
        let current_dir = self.source_sort_dir;
        let current_filter = self.source_filter;
        let active =
            current_sort != SourceSortKey::Manual || current_filter != SourceStatusFilter::All;
        let tooltip = self.t("rssSourceSortAndFilter", cx);
        let sort_section = self.t("rssSourceSortSection", cx);
        let filter_section = self.t("rssSourceFilterSection", cx);
        let asc_label = self.t("viewSortAscending", cx);
        let desc_label = self.t("viewSortDescending", cx);
        let sort_items: Vec<_> = SourceSortKey::ALL
            .into_iter()
            .map(|key| (key, self.t(key.label_key(), cx)))
            .collect();
        let filter_items: Vec<_> = SourceStatusFilter::ALL
            .into_iter()
            .map(|filter| (filter, self.t(filter.label_key(), cx)))
            .collect();
        let mut trigger = Button::new("rss-source-sort-filter")
            .ghost()
            .compact()
            .small()
            .icon(
                Icon::new(FluxIcon::ArrowUpDown)
                    .size(theme.extended().icon.md)
                    .text_color(if active {
                        colors.primary
                    } else {
                        colors.muted_foreground
                    }),
            )
            .tooltip(tooltip);
        if active {
            trigger = trigger.text_color(colors.primary);
        }
        trigger
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = menu.label(sort_section.clone());
                for (key, label) in &sort_items {
                    let view = view.clone();
                    let key = *key;
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(key == current_sort)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| this.set_source_sort(key, cx));
                            }),
                    );
                }
                if current_sort.supports_direction() {
                    menu = menu.separator();
                    let view_asc = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(asc_label.clone())
                            .checked(current_dir == SourceSortDir::Asc)
                            .on_click(move |_, _, cx| {
                                view_asc.update(cx, |this, cx| {
                                    this.set_source_sort_dir(SourceSortDir::Asc, cx)
                                });
                            }),
                    );
                    let view_desc = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(desc_label.clone())
                            .checked(current_dir == SourceSortDir::Desc)
                            .on_click(move |_, _, cx| {
                                view_desc.update(cx, |this, cx| {
                                    this.set_source_sort_dir(SourceSortDir::Desc, cx)
                                });
                            }),
                    );
                }
                menu = menu.separator().label(filter_section.clone());
                for (filter, label) in &filter_items {
                    let view = view.clone();
                    let filter = *filter;
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(filter == current_filter)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| this.set_source_filter(filter, cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = active_theme(cx);
        let spacing = theme.tokens().spacing;
        let radius_sm = theme.tokens().radius.sm;
        let foreground = theme.tokens().colors.foreground;
        let caption = theme.extended().caption;
        let icon_sm = theme.extended().icon.sm;
        let nav_hover = theme.extended().colors.nav_hover;
        let tertiary = theme.extended().colors.text_tertiary;
        let stale = self.controller.stale;
        let source_query = self.source_search.read(cx).value().to_string();
        let query_trimmed = source_query.trim();
        let query_lower = query_trimmed.to_lowercase();
        let total_sources = self.controller.sources.len();
        let visible_indices = visible_source_indices(
            &self.controller.sources,
            &source_query,
            self.source_filter,
            self.source_sort,
            self.source_sort_dir,
        );
        let visible_drafts: Vec<_> = if self.source_filter == SourceStatusFilter::All {
            self.controller
                .sync
                .drafts()
                .iter()
                .filter(|draft| {
                    query_lower.is_empty() || draft.label.to_lowercase().contains(&query_lower)
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let filter_active =
            !query_trimmed.is_empty() || self.source_filter != SourceStatusFilter::All;
        let allow_reorder = can_reorder_sources(
            total_sources,
            &source_query,
            self.source_filter,
            self.source_sort,
        );
        let count_text = if filter_active {
            format!("{}/{}", visible_indices.len(), total_sources)
        } else {
            total_sources.to_string()
        };
        let has_any_sources = total_sources > 0 || !self.controller.sync.drafts().is_empty();
        #[cfg(target_os = "macos")]
        let transfer_button = Some(self.transfer_button(cx));
        #[cfg(not(target_os = "macos"))]
        let transfer_button = None::<AnyElement>;
        let show_active_bar = self.source_filter != SourceStatusFilter::All
            || self.source_sort != SourceSortKey::Manual;
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(spacing.xs)
                    .pl(spacing.lg)
                    .pr(spacing.sm)
                    .pt(spacing.md)
                    .pb(spacing.sm)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(caption.size)
                            .line_height(caption.line_height)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tertiary)
                            .child(self.t("rssSubscriptions", cx)),
                    )
                    .child(caption_number(count_text, cx))
                    .child(div().flex_1())
                    .when(total_sources > 0, |bar| {
                        bar.child(self.render_source_sort_filter_button(cx))
                    })
                    .children(transfer_button)
                    .child(Self::tool_button(
                        "rss-add-source",
                        self.t("rssAddSource", cx),
                        Self::tool_icon(FluxIcon::Plus, false, cx),
                        false,
                        stale,
                        |this, window, cx| this.open_editor(None, window, cx),
                        cx,
                    )),
            )
            .when(has_any_sources, |sidebar| {
                sidebar.child(
                    div()
                        .flex_none()
                        .px(spacing.sm)
                        .pb(spacing.xs)
                        .on_action(cx.listener(|this, _: &Escape, window, cx| {
                            if !this.source_search.read(cx).value().is_empty() {
                                this.source_search.update(cx, |input, cx| {
                                    input.set_value("", window, cx);
                                });
                                cx.notify();
                            }
                        }))
                        .child(
                            Input::new(&self.source_search)
                                .control(cx)
                                .cleanable(true)
                                .prefix(
                                    Icon::new(FluxIcon::Search)
                                        .size(icon_sm)
                                        .text_color(tertiary),
                                ),
                        ),
                )
            })
            .when(has_any_sources && show_active_bar, |sidebar| {
                let dir_arrow = match self.source_sort_dir {
                    SourceSortDir::Asc => "↑",
                    SourceSortDir::Desc => "↓",
                };
                let next_dir_hint = self.t(
                    match self.source_sort_dir {
                        SourceSortDir::Asc => "viewSortDescending",
                        SourceSortDir::Desc => "viewSortAscending",
                    },
                    cx,
                );
                sidebar.child(
                    h_flex()
                        .flex_none()
                        .items_center()
                        .gap(spacing.xs)
                        .px(spacing.md)
                        .pb(spacing.xs)
                        .when(self.source_filter != SourceStatusFilter::All, |bar| {
                            bar.child(
                                Button::new("rss-source-filter-pill")
                                    .outline()
                                    .xsmall()
                                    .label(format!(
                                        "{} ×",
                                        self.t(self.source_filter.label_key(), cx)
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_source_filter(SourceStatusFilter::All, cx);
                                    })),
                            )
                        })
                        .child(div().flex_1())
                        .when(self.source_sort != SourceSortKey::Manual, |bar| {
                            let sort_label = format!(
                                "{} {}",
                                self.t(self.source_sort.label_key(), cx),
                                dir_arrow
                            );
                            bar.child(
                                meta_text(cx)
                                    .id("rss-source-sort-dir-toggle")
                                    .truncate()
                                    .cursor_pointer()
                                    .rounded(radius_sm)
                                    .px(spacing.xs)
                                    .py(px(1.))
                                    .hover(move |style| style.bg(nav_hover).text_color(foreground))
                                    .tooltip(move |window, cx| {
                                        tooltip_view(next_dir_hint.clone(), window, cx)
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_source_sort_dir(cx);
                                    }))
                                    .child(sort_label),
                            )
                        }),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .px(spacing.sm)
                    .pb(spacing.sm)
                    .gap(spacing.xxs)
                    .when(!has_any_sources, |list| {
                        list.child(
                            meta_text(cx)
                                .px(spacing.sm)
                                .py(spacing.lg)
                                .child(self.t("rssSidebarEmptyHint", cx)),
                        )
                    })
                    .when(
                        has_any_sources && visible_indices.is_empty() && visible_drafts.is_empty(),
                        |list| {
                            list.child(
                                v_flex()
                                    .items_start()
                                    .gap(spacing.xs)
                                    .px(spacing.sm)
                                    .py(spacing.lg)
                                    .child(meta_text(cx).child(self.t("rssSourceNoMatch", cx)))
                                    .child(
                                        Button::new("rss-source-clear-filter")
                                            .outline()
                                            .small()
                                            .label(self.t("rssSourceClearFilter", cx))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.clear_source_filter(window, cx);
                                            })),
                                    ),
                            )
                        },
                    )
                    .children(
                        visible_drafts
                            .into_iter()
                            .map(|draft| self.render_draft(draft, cx))
                            .collect::<Vec<_>>(),
                    )
                    .children(visible_indices.into_iter().map(|index| {
                        self.render_source(
                            index,
                            &self.controller.sources[index],
                            allow_reorder,
                            cx,
                        )
                    }))
                    .overflow_y_scrollbar(),
            )
            .context_menu(Self::source_menu(None, cx))
    }
}

/// 元信息文字：xs + 三级文字色。
fn meta_text(cx: &App) -> Div {
    let theme = active_theme(cx);
    let xs = theme.tokens().typography.xs;
    div()
        .text_size(xs.size)
        .line_height(xs.line_height)
        .text_color(theme.extended().colors.text_tertiary)
}

/// 中性小徽标（条目状态）；`tone` 仅用于需要提示的状态（如任务丢失）。
/// 列宽固定，长文案会被截断，悬停提示展示完整状态文字。
fn status_badge(
    id: SharedString,
    text: SharedString,
    tone: Option<Hsla>,
    cx: &App,
) -> Stateful<Div> {
    status_badge_body(id, text.clone(), tone, cx)
        .tooltip(move |window, cx| tooltip_view(text.clone(), window, cx))
}

fn status_badge_body(
    id: SharedString,
    text: SharedString,
    tone: Option<Hsla>,
    cx: &App,
) -> Stateful<Div> {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let caption = theme.extended().caption;
    div()
        .id(id)
        .min_w_0()
        .max_w_full()
        .truncate()
        .px(tokens.spacing.xs + tokens.spacing.xxs)
        .py(px(1.))
        .rounded(tokens.radius.sm)
        .bg(tokens.colors.muted)
        .text_size(caption.size)
        .line_height(caption.line_height)
        .font_weight(FontWeight::MEDIUM)
        .text_color(tone.unwrap_or(tokens.colors.muted_foreground))
        .child(text)
}

fn transparent(color: Hsla) -> Hsla {
    Hsla { a: 0., ..color }
}

impl Render for RssView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_sync(cx);
        #[cfg(target_os = "macos")]
        if std::mem::take(&mut self.refresh_accepted) {
            let message = self.t("rssRefreshAccepted", cx);
            window.defer(cx, move |window, cx| {
                window.push_notification(toast::info(message), cx);
            });
        }
        let count = std::mem::take(&mut self.pending_new_items);
        if count > 0 {
            let message = self.with("rssItemsUpdated", &[("n", &count.to_string())], cx);
            window.defer(cx, move |window, cx| {
                window.push_notification(toast::info(message), cx);
            });
        }
        // 语言切换后同步搜索框 placeholder。
        let placeholder = self.t("rssSearchHint", cx);
        if placeholder != self.search_placeholder {
            self.search_placeholder = placeholder.clone();
            self.search.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
        }
        let source_placeholder = self.t("rssSourceSearchHint", cx);
        if source_placeholder != self.source_search_placeholder {
            self.source_search_placeholder = source_placeholder.clone();
            self.source_search.update(cx, |input, cx| {
                input.set_placeholder(source_placeholder, window, cx);
            });
        }
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let control_height = theme.density().control;
        let search_width = theme.text_extent(SEARCH_WIDTH);
        let colors = tokens.colors;
        let surface = theme.pane(Pane::Surface);
        let xs = tokens.typography.xs;
        let stale = self.controller.stale;
        let source = self
            .controller
            .sources
            .iter()
            .find(|source| {
                Some(source.source_id.as_str()) == self.controller.selected_source.as_deref()
            })
            .cloned();
        let query = self.search.read(cx).value().trim().to_lowercase();
        let visible = self.controller.visible_indices(&query, self.oldest_first);
        let all_visible = !visible.is_empty()
            && visible.iter().all(|&index| {
                self.controller
                    .selected
                    .contains(&self.controller.items[index].guid)
            });
        let any_visible = visible.iter().any(|&index| {
            self.controller
                .selected
                .contains(&self.controller.items[index].guid)
        });
        let selected_count = self.controller.selected.len();
        let selected_guids: Vec<_> = self.controller.selected.iter().cloned().collect();
        let selected_for_ignore: Vec<_> = self
            .controller
            .items
            .iter()
            .filter(|item| item.status == 0 && self.controller.selected.contains(&item.guid))
            .map(|item| item.guid.clone())
            .collect();
        let mut main = v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(surface)
            .when_some(self.last_error.clone(), |page, error| {
                page.child(
                    div()
                        .flex_none()
                        .px(tokens.spacing.lg)
                        .py(tokens.spacing.xs + tokens.spacing.xxs)
                        .bg(colors.destructive.opacity(0.08))
                        .text_size(xs.size)
                        .line_height(xs.line_height)
                        .text_color(colors.destructive)
                        .child(error),
                )
            })
            .when_some(self.feedback.clone(), |page, feedback| {
                page.child(
                    h_flex()
                        .flex_none()
                        .items_center()
                        .px(tokens.spacing.lg)
                        .py(tokens.spacing.xxs)
                        .gap(tokens.spacing.md)
                        .bg(colors.accent)
                        .child(
                            div()
                                .flex_1()
                                .text_size(xs.size)
                                .line_height(xs.line_height)
                                .text_color(colors.foreground)
                                .child(feedback),
                        )
                        .child(
                            Button::new("rss-dismiss-feedback")
                                .ghost()
                                .label(self.t("close", cx))
                                .control(cx)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.feedback = None;
                                    cx.notify();
                                })),
                        ),
                )
            });
        if let Some(source) = source {
            let title = SharedString::from(display_name(&source));
            let unhealthy = !source.last_error.is_empty();
            #[cfg(target_os = "macos")]
            let status = if unhealthy && source.enabled {
                self.health_history(&source, cx)
            } else {
                self.status_line(&source, cx)
            };
            #[cfg(not(target_os = "macos"))]
            let status = self.status_line(&source, cx);
            let disabling = self.controller.disabling.as_deref() == Some(source.source_id.as_str());
            let mutation_busy =
                stale || self.controller.delete_busy || self.controller.disabling.is_some();
            let source_for_manage = source.clone();
            let source_for_delete = source.clone();
            let tooltip_title = title.clone();
            #[cfg(target_os = "macos")]
            let guidance = unhealthy.then(|| self.source_guidance(&source, true, cx));
            #[cfg(not(target_os = "macos"))]
            let guidance: Option<String> = None;
            main = main.child(
                v_flex()
                    .flex_none()
                    .px(tokens.spacing.lg)
                    .py(tokens.spacing.md)
                    .gap(tokens.spacing.md)
                    .border_b(extended.stroke.thin)
                    .border_color(extended.colors.hairline)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(tokens.spacing.sm)
                            .child(
                                Icon::new(source_icon(&source))
                                    .size(extended.icon.lg)
                                    .text_color(if unhealthy {
                                        colors.destructive
                                    } else {
                                        colors.muted_foreground
                                    }),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .id("rss-selected-source-title")
                                            .truncate()
                                            .text_ellipsis_middle()
                                            .text_size(tokens.typography.sm.size)
                                            .line_height(tokens.typography.sm.line_height)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.foreground)
                                            .tooltip(move |window, cx| {
                                                tooltip_view(tooltip_title.clone(), window, cx)
                                            })
                                            .child(title),
                                    )
                                    .child(
                                        meta_text(cx)
                                            .when(
                                                !unhealthy || !cfg!(target_os = "macos"),
                                                |line| line.truncate(),
                                            )
                                            .font_features(tabular_numbers())
                                            .when(unhealthy, |this| {
                                                this.text_color(colors.destructive)
                                            })
                                            .child(status),
                                    )
                                    .when_some(guidance, |body, message| {
                                        body.child(meta_text(cx).whitespace_normal().child(message))
                                    })
                                    .when(directory_provider(&source.provider_id), |body| {
                                        body.child(
                                            meta_text(cx).child(self.t("rssSourceLocalOnly", cx)),
                                        )
                                    }),
                            )
                            .child(Self::tool_button(
                                "rss-manage",
                                self.t("rssManageTitle", cx),
                                Self::tool_icon(FluxIcon::Settings, false, cx),
                                false,
                                stale || disabling,
                                move |this, window, cx| {
                                    this.open_editor(Some(source_for_manage.clone()), window, cx)
                                },
                                cx,
                            ))
                            .when(source.enabled, |bar| {
                                let id = source.source_id.clone();
                                let updated_at = source.updated_at;
                                bar.child(Self::tool_button(
                                    "rss-disable",
                                    self.t("rssDisableSource", cx),
                                    Self::tool_icon(FluxIcon::Power, disabling, cx),
                                    false,
                                    mutation_busy,
                                    move |this, _, cx| this.disable_source(&id, updated_at, cx),
                                    cx,
                                ))
                            })
                            .child(Self::tool_button(
                                "rss-delete",
                                self.t("rssDeleteSource", cx),
                                Self::tool_icon(FluxIcon::Trash2, self.controller.delete_busy, cx),
                                true,
                                mutation_busy,
                                move |this, window, cx| {
                                    this.confirm_delete(source_for_delete.clone(), window, cx)
                                },
                                cx,
                            )),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap(tokens.spacing.xs)
                            .child(
                                Button::new("rss-sort")
                                    .ghost()
                                    .icon(FluxIcon::ArrowUpDown)
                                    .label(self.t(
                                        if self.oldest_first {
                                            "rssSortOldest"
                                        } else {
                                            "rssSortNewest"
                                        },
                                        cx,
                                    ))
                                    .control(cx)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.oldest_first = !this.oldest_first;
                                        this.schedule_persist_prefs(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("rss-read-all")
                                    .ghost()
                                    .icon(FluxIcon::Check)
                                    .label(self.t("rssMarkAllRead", cx))
                                    .control(cx)
                                    .busy(self.controller.read_busy || self.read_hold.is_held())
                                    .disabled(
                                        stale
                                            || self.controller.read_busy
                                            || self.read_hold.is_held(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.read_hold.start(cx);
                                        this.read_all(cx)
                                    })),
                            )
                            .child(
                                Button::new("rss-refresh")
                                    .ghost()
                                    .icon(FluxIcon::RotateCw)
                                    .label(self.t(
                                        if self.controller.refresh_busy
                                            || self.refresh_hold.is_held()
                                        {
                                            "rssRefreshing"
                                        } else {
                                            "rssRefreshNow"
                                        },
                                        cx,
                                    ))
                                    .control(cx)
                                    .busy(
                                        self.controller.refresh_busy || self.refresh_hold.is_held(),
                                    )
                                    .disabled(
                                        stale
                                            || self.controller.refresh_busy
                                            || self.refresh_hold.is_held(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_hold.start(cx);
                                        this.refresh(cx)
                                    })),
                            )
                            .child(div().flex_1().min_w(tokens.spacing.sm))
                            .child(
                                div().w(search_width).child(
                                    Input::new(&self.search).control(cx).prefix(
                                        Icon::new(FluxIcon::Search)
                                            .size(extended.icon.md)
                                            .text_color(extended.colors.text_tertiary),
                                    ),
                                ),
                            ),
                    ),
            );
            if !visible.is_empty() || selected_count > 0 {
                let select_state = if all_visible {
                    CheckState::Checked
                } else if any_visible {
                    CheckState::Indeterminate
                } else {
                    CheckState::Unchecked
                };
                main = main.child(
                    h_flex()
                        .flex_wrap()
                        .flex_none()
                        .items_center()
                        .gap(tokens.spacing.sm)
                        .px(tokens.spacing.lg)
                        .py(tokens.spacing.xxs)
                        .border_b(extended.stroke.thin)
                        .border_color(extended.colors.hairline)
                        .child(
                            h_flex()
                                .id("rss-select-visible")
                                .h(control_height)
                                .items_center()
                                .gap(tokens.spacing.md)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let query = this.search.read(cx).value().to_string();
                                    this.controller.select_visible(
                                        &query,
                                        this.oldest_first,
                                        !all_visible,
                                    );
                                    cx.notify();
                                }))
                                .child(check_mark(select_state, cx))
                                .child(
                                    div()
                                        .text_size(xs.size)
                                        .line_height(xs.line_height)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(extended.colors.text_tertiary)
                                        .child(self.t("rssSelectVisible", cx)),
                                ),
                        )
                        .when(!visible.is_empty(), |bar| {
                            bar.child(
                                Button::new("rss-download-all-eligible")
                                    .ghost()
                                    .label(self.t("rssDownloadAllEligible", cx))
                                    .control(cx)
                                    .disabled(
                                        stale
                                            || self.controller.loading
                                            || !visible.iter().any(|&index| {
                                                self.controller.is_bulk_download_candidate(
                                                    &self.controller.items[index],
                                                )
                                            }),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.confirm_download_all(window, cx);
                                    })),
                            )
                        })
                        .when(selected_count > 0, |bar| {
                            bar.child(
                                div()
                                    .text_size(xs.size)
                                    .line_height(xs.line_height)
                                    .font_features(tabular_numbers())
                                    .text_color(colors.muted_foreground)
                                    .child(self.with(
                                        "rssSelectedCount",
                                        &[("n", &selected_count.to_string())],
                                        cx,
                                    )),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("rss-clear-selection")
                                    .ghost()
                                    .label(self.t("rssClearSelection", cx))
                                    .control(cx)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.controller.selected.clear();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("rss-ignore-selected")
                                    .outline()
                                    .label(self.t("rssIgnoreSelected", cx))
                                    .control(cx)
                                    .disabled(
                                        stale
                                            || selected_for_ignore.iter().all(|guid| {
                                                self.controller.busy.contains(&format!(
                                                    "{}\0{guid}",
                                                    source.source_id
                                                ))
                                            }),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.act(selected_for_ignore.clone(), "ignore", cx)
                                    })),
                            )
                            .child(
                                Button::new("rss-download-selected")
                                    .primary()
                                    .label(self.t("rssDownloadSelected", cx))
                                    .control(cx)
                                    .disabled(
                                        stale
                                            || selected_guids.iter().all(|guid| {
                                                self.controller.busy.contains(&format!(
                                                    "{}\0{guid}",
                                                    source.source_id
                                                ))
                                            }),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.act(selected_guids.clone(), "download", cx)
                                    })),
                            )
                        }),
                );
            }
            if self.controller.loading && visible.is_empty() {
                main = main.child(self.render_empty_keys(
                    "rssEmptyFetching",
                    "rssEmptyFetchingHint",
                    cx,
                ));
            } else if visible.is_empty() {
                if !query.is_empty() && !self.controller.items.is_empty() {
                    main = main.child(self.render_empty(
                        FluxIcon::Search,
                        None,
                        SharedString::from(self.with("rssNoMatch", &[("query", &query)], cx)),
                        None,
                        cx,
                    ));
                } else if unhealthy || self.load_error {
                    let retry_fetch = self.load_error;
                    let source_for_manage = source.clone();
                    main = main.child(
                        self.render_empty(
                            FluxIcon::CircleAlert,
                            Some(colors.destructive),
                            self.t("rssEmptyError", cx),
                            Some(self.t(
                                if source.provider_id == FOLDER {
                                    editor::folder_error_key(&source.last_error)
                                } else if directory_provider(&source.provider_id) {
                                    editor::remote_error_key(&source.last_error)
                                } else {
                                    "rssEmptyErrorHint"
                                },
                                cx,
                            )),
                            cx,
                        )
                        .child(
                            h_flex()
                                .pt(tokens.spacing.xs)
                                .gap(tokens.spacing.sm)
                                .child(
                                    Button::new("rss-empty-retry")
                                        .outline()
                                        .label(self.t("rssEmptyRetry", cx))
                                        .control(cx)
                                        .busy(
                                            self.retry_hold.is_held()
                                                || if retry_fetch {
                                                    self.controller.loading
                                                } else {
                                                    self.controller.refresh_busy
                                                },
                                        )
                                        .disabled(
                                            stale
                                                || self.retry_hold.is_held()
                                                || if retry_fetch {
                                                    self.controller.loading
                                                } else {
                                                    self.controller.refresh_busy
                                                },
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.retry_hold.start(cx);
                                            if retry_fetch {
                                                this.fetch_items(cx);
                                                cx.notify();
                                            } else {
                                                this.refresh(cx);
                                            }
                                        })),
                                )
                                .child(
                                    Button::new("rss-empty-manage")
                                        .outline()
                                        .label(self.t("rssCheckConfig", cx))
                                        .control(cx)
                                        .disabled(stale || disabling)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_editor(
                                                Some(source_for_manage.clone()),
                                                window,
                                                cx,
                                            )
                                        })),
                                ),
                        ),
                    );
                } else if !source.seeded && source.enabled {
                    main = main.child(self.render_empty_keys(
                        "rssEmptyFetching",
                        "rssEmptyFetchingHint",
                        cx,
                    ));
                } else {
                    main = main.child(self.render_empty_keys("rssEmptyTitle", "rssEmptyDesc", cx));
                }
            } else {
                let count = visible.len();
                main = main.child(
                    uniform_list(
                        "rss-items",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|index| {
                                    this.render_item(
                                        this.controller.items[visible[index]].clone(),
                                        cx,
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .min_h_0()
                    .w_full(),
                );
            }
        } else {
            main = main.child(
                self.render_empty_keys("rssAddSource", "rssSidebarEmptyHint", cx)
                    .child(
                        Button::new("rss-empty-add-source")
                            .primary()
                            .icon(FluxIcon::Plus)
                            .label(self.t("rssAddSource", cx))
                            .control(cx)
                            .disabled(stale)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_editor(None, window, cx)
                            })),
                    ),
            );
        }
        let mut panel = SidebarPanel::new("rss-content", &self.sidebar, main, window, cx);
        if panel.is_sidebar_visible() {
            panel = panel.sidebar(self.render_sidebar(cx));
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::{fetch_age_changes_in, fetch_age_label};

    #[test]
    fn fetch_age_refresh_fires_exactly_when_the_label_changes() {
        for age in [
            0,
            59,
            60,
            61,
            3_599,
            3_600,
            5 * 3_600 + 7,
            86_399,
            86_400,
            3 * 86_400 + 1,
        ] {
            let delay = i64::try_from(fetch_age_changes_in(age).as_secs()).unwrap_or(i64::MAX);
            assert!(delay > 0, "age {age}");
            assert_eq!(
                fetch_age_label(age + delay - 1),
                fetch_age_label(age),
                "age {age}"
            );
            assert_ne!(
                fetch_age_label(age + delay),
                fetch_age_label(age),
                "age {age}"
            );
        }
    }
}
