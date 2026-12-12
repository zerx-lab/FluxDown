//! 离线下载页视图：状态、会话快照消费、加载 / 刷新 / 轮询 / 本地重绘计时。
//!
//! 绘制在 `pages/`，用户动作（新建、取回、删除）在 `actions.rs`，对话框在 `dialogs/`。
//!
//! 刷新策略：进入页面与手动刷新拉额度 + 第一页；只有页面可见（主窗口当前路由是本页且窗口可见）
//! 并且已加载的任务里有未结束的，才每 5 秒重拉第一页并按 id 合并（第一页以外仍未结束的任务，每次
//! 另外逐个拉详情，数量有上限）；任务由未结束变结束时顺带刷新
//! 额度。其余情况零请求，连定时器也不挂。账号变化（登出 / 换号）时清空并重载，旧请求回来按
//! `account_epoch` 丢弃。
//!
//! 本地重绘（不发请求）：页面可见且有正在下载的任务时每秒刷新一次时钟（进度外推、速度、剩余时间）；
//! 否则页面可见且有保留倒计时时每 30 秒一次；页面不可见时不挂计时器。

use std::{cell::Cell, collections::HashSet, rc::Rc, sync::Arc, time::Duration, time::Instant};

use fluxdown_protocol::{
    AgentEvent, AgentPreferencesDto, AgentSnapshot, OfflineListParams, OfflineQuotaDto,
    OfflineTaskDto, OfflineTaskPageDto, RpcErrorData, ServiceEvent,
};
use fluxdown_ui_components::toast;
use fluxdown_ui_i18n::Translator;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, Focusable, Pixels,
    ScrollHandle, SharedString, Subscription, WeakEntity, WeakFocusHandle, Window, px,
};
use gpui_component::{
    WindowExt as _,
    input::{InputEvent, TextareaState},
    notification::Notification,
};
use jiff::ZonedDateTime;

use crate::{
    OfflinePort,
    dialogs::create::CreateDialog,
    model::{
        create::Tone,
        errors,
        format::local_now,
        layout::Layout,
        list::{TaskFilter, TaskList},
        progress::ProgressTracker,
        selection::Selection,
        source::{InputAnalysis, analyze},
        torrent::TorrentFile,
    },
    strings,
};

/// 偏好键：任务列表布局（`"list"` / `"grid"`）。设备本地，不在云同步目录里。
pub const LAYOUT_PREF: &str = "ui.offline_layout";

/// 轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// 每页任务数。
const PAGE_SIZE: u32 = 30;
/// 有任务在下载时的本地重绘间隔。
const LIVE_TICK: Duration = Duration::from_secs(1);
/// 只有保留倒计时时的本地重绘间隔。
const COUNTDOWN_TICK: Duration = Duration::from_secs(30);

/// 「查看离线任务」通知，可见性撤回时移除。
pub(crate) struct OfflineNavNotice;

/// app 注入的窗口动作。
pub type WindowAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// 写偏好的宿主动作:参数为偏好键对应的取值。
pub type PrefAction = Rc<dyn Fn(&str, &mut App)>;

/// 离线下载页需要宿主完成的动作。
pub struct OfflineHost {
    /// 打开账户页（登录、资料、套餐都在那里）。
    pub open_account: WindowAction,
    /// 打开套餐购买对话框。
    pub open_plan_purchase: WindowAction,
    /// 切到下载页（取回后查看本机任务）。
    pub open_downloads: WindowAction,
    /// 切到离线下载页（从其他入口新建离线任务后查看）。
    pub open_offline: WindowAction,
    /// 本页是不是主窗口当前激活的路由。
    pub page_active: Rc<dyn Fn(&App) -> bool>,
    /// 把列表布局写进设备本地偏好 [`LAYOUT_PREF`]（参数为 `"list"` / `"grid"`）。
    pub set_layout: PrefAction,
}

/// 页面主体该显示什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// 还没拿到第一份数据。
    Loading,
    SignedOut,
    /// 已登录但套餐未开通离线下载。
    Disabled,
    Ready,
    /// 首次加载失败（没有任何数据可显示），附原因文案键。
    Failed(&'static str),
}

/// 一次重拉的来由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// 进入页面 / 重连 / 账号变化后：额度 + 第一页，失败只改页面状态。
    Full,
    /// 用户点刷新：同 `Full`，已有数据时失败弹提示。
    Manual,
    /// 轮询：只拉第一页，失败静默。
    Poll,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Account {
    /// 还没收到过快照。
    Unknown,
    SignedOut,
    SignedIn(String),
}

struct Fetched {
    quota: Option<Result<OfflineQuotaDto, RpcErrorData>>,
    page: Option<Result<OfflineTaskPageDto, RpcErrorData>>,
}

struct TrackedDialog {
    focus: WeakFocusHandle,
    epoch: u64,
    _subscription: Subscription,
}

pub struct OfflineView {
    pub(crate) translator: Entity<Translator>,
    pub(crate) port: Arc<dyn OfflinePort>,
    pub(crate) host: OfflineHost,
    window: AnyWindowHandle,
    window_visible: bool,
    _visibility: Subscription,
    account: Account,
    pub(crate) account_epoch: u64,
    pub(crate) feature_visible: bool,
    /// agent 连接中断：不发新请求，页面保留最后一次数据。
    pub(crate) stale: bool,
    pub(crate) gate: Gate,
    pub(crate) quota: Option<OfflineQuotaDto>,
    pub(crate) list: TaskList,
    pub(crate) filter: TaskFilter,
    pub(crate) layout: Layout,
    pub(crate) refreshing: bool,
    refresh_after_creation_pending: bool,
    /// 最近一次发起刷新的时刻（窗口重新可见时据此决定要不要立即补刷）。
    last_refresh: Option<Instant>,
    pub(crate) loading_more: bool,
    polling: bool,
    /// 渲染用的当前时间（进入页面、每次刷新与本地重绘时更新，不在渲染里取，保证一帧内一致）。
    pub(crate) now: ZonedDateTime,
    /// 渲染用的单调时钟，与 `now` 同步更新；进度外推按它计算。
    pub(crate) clock: Instant,
    /// 下载阶段任务的实时进度样本。
    pub(crate) progress: ProgressTracker,
    /// 当前挂着的本地重绘间隔；`None` = 没挂。
    ticker: Option<Duration>,
    tick_generation: u64,
    /// 任务区上一帧量到的宽度（决定表格列与网格列数）。
    pub(crate) body_width: Rc<Cell<Pixels>>,
    pub(crate) scroll: ScrollHandle,
    /// 页面根焦点：键位上下文 [`crate::commands::KEY_CONTEXT`] 生效的前提。
    pub(crate) focus_handle: FocusHandle,
    /// 多选（全选 / 批量删除等）；只含当前筛选下可见的任务。
    pub(crate) selection: Selection,
    // 新建
    pub(crate) input: Entity<TextareaState>,
    input_placeholder: SharedString,
    pub(crate) analysis: InputAnalysis,
    /// 输入过程中不报「无法识别」，提交或失焦后才显示。
    pub(crate) show_invalid: bool,
    pub(crate) torrents: Vec<TorrentFile>,
    /// 种子文件相关的提示（超限 / 读取失败），文案已展开。
    pub(crate) torrent_notice: Option<SharedString>,
    pub(crate) picking_torrent: bool,
    pub(crate) creating: bool,
    /// 打开着的新建对话框（对话框关闭后实体随之释放）。
    pub(crate) create_dialog: Option<WeakEntity<CreateDialog>>,
    dialogs: Vec<TrackedDialog>,
    // 行操作进行中的任务 id
    pub(crate) deleting: HashSet<String>,
    pub(crate) fetching: HashSet<String>,
    /// 正在补刷新详情的后续页任务 id（见 [`OfflineView::refresh_tail`]）。
    tail_refreshing: HashSet<String>,
}

impl OfflineView {
    pub fn new(
        translator: Entity<Translator>,
        port: Arc<dyn OfflinePort>,
        host: OfflineHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&translator, |_, _, cx| cx.notify()).detach();
        let input_placeholder = SharedString::from(
            translator
                .read(cx)
                .text_with(strings::INPUT_PLACEHOLDER, &[]),
        );
        let input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder(input_placeholder.clone()));
        cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.input_changed(cx),
                InputEvent::Blur => this.input_blurred(cx),
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.submit(window, cx),
                _ => {}
            },
        )
        .detach();
        let this = cx.weak_entity();
        let visibility = window.observe_window_visibility(move |visibility, _, cx| {
            let Ok(()) = this.update(cx, |this, cx| {
                this.visibility_changed(visibility.is_visible(), cx);
            }) else {
                // 视图已释放，观察随之失效。
                return;
            };
        });
        Self {
            translator,
            port,
            host,
            window: window.window_handle(),
            window_visible: window.is_visible(),
            _visibility: visibility,
            account: Account::Unknown,
            account_epoch: 0,
            feature_visible: false,
            stale: false,
            gate: Gate::Loading,
            quota: None,
            list: TaskList::default(),
            filter: TaskFilter::default(),
            layout: Layout::default(),
            refreshing: false,
            refresh_after_creation_pending: false,
            last_refresh: None,
            loading_more: false,
            polling: false,
            now: local_now(),
            clock: Instant::now(),
            progress: ProgressTracker::default(),
            ticker: None,
            tick_generation: 0,
            body_width: Rc::new(Cell::new(px(0.))),
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            selection: Selection::default(),
            input,
            input_placeholder,
            analysis: InputAnalysis::default(),
            show_invalid: false,
            torrents: Vec::new(),
            torrent_notice: None,
            picking_torrent: false,
            creating: false,
            create_dialog: None,
            dialogs: Vec::new(),
            deleting: HashSet::new(),
            fetching: HashSet::new(),
            tail_refreshing: HashSet::new(),
        }
    }

    pub(crate) fn t(&self, key: &str, cx: &App) -> SharedString {
        SharedString::from(self.translator.read(cx).text(key).to_owned())
    }

    pub(crate) fn with(&self, key: &str, args: &[(&str, &str)], cx: &App) -> SharedString {
        SharedString::from(self.translator.read(cx).text_with(key, args))
    }

    /// 语言切换后同步输入框占位文案（需要窗口，放在新建对话框的渲染入口）。
    pub(crate) fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = self.t(strings::INPUT_PLACEHOLDER, cx);
        if placeholder != self.input_placeholder {
            self.input_placeholder = placeholder.clone();
            self.input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
    }

    // ───────────────────────── 会话事件 ─────────────────────────

    pub fn replace_snapshot(&mut self, snapshot: &AgentSnapshot, cx: &mut Context<Self>) {
        self.apply_preferences(&snapshot.preferences);
        let was_stale = std::mem::replace(&mut self.stale, false);
        let user = snapshot
            .session
            .as_ref()
            .map(|session| session.user.id.clone());
        if !self.set_account(user, cx) && was_stale && (self.host.page_active)(cx) {
            self.start_refresh(Refresh::Full, cx);
        }
        cx.notify();
    }

    pub fn apply_event(&mut self, event: &ServiceEvent, cx: &mut Context<Self>) {
        match event {
            ServiceEvent::Agent(AgentEvent::SessionChanged(session)) => {
                let user = (**session).as_ref().map(|session| session.user.id.clone());
                if self.set_account(user, cx) {
                    cx.notify();
                }
            }
            ServiceEvent::Agent(AgentEvent::PreferencesChanged(preferences))
                if self.apply_preferences(preferences) =>
            {
                cx.notify();
            }
            _ => {}
        }
    }

    pub fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.stale = true;
        cx.notify();
    }

    /// 宿主关闭入口时停止刷新、作废在途回写并关闭本页拥有的对话框。
    pub fn set_feature_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.feature_visible == visible {
            return;
        }
        self.feature_visible = visible;
        if !visible {
            self.reset_account_data();
            self.sync_timers(cx);
            let handle = self.window;
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                if let Err(error) = handle.update(cx, |_, window, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |view, cx| view.close_owned_dialog(window, cx));
                    }
                    window.remove_notification::<OfflineNavNotice>(cx);
                }) {
                    log::debug!("offline view window released: {error:#}");
                }
            });
        }
        cx.notify();
    }

    pub(crate) fn track_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // GPUI 打开对话框时立刻聚焦其容器，句柄也覆盖对话框内的后续焦点。
        let Some(focus) = window.focused(cx) else {
            return;
        };
        self.dialogs
            .retain(|dialog| dialog.focus.upgrade().is_some());
        let subscription = cx.on_focus_in(&focus, window, |this, window, cx| {
            this.close_owned_dialog(window, cx);
        });
        self.dialogs.push(TrackedDialog {
            focus: focus.downgrade(),
            epoch: self.account_epoch,
            _subscription: subscription,
        });
    }

    fn close_owned_dialog(&self, window: &mut Window, cx: &mut App) {
        if self.dialogs.iter().any(|dialog| {
            dialog.epoch != self.account_epoch
                && dialog
                    .focus
                    .upgrade()
                    .is_some_and(|focus| focus.contains_focused(window, cx))
        }) {
            window.close_dialog(cx);
        }
    }

    /// 偏好 → 布局；返回是否变化。
    fn apply_preferences(&mut self, preferences: &AgentPreferencesDto) -> bool {
        let layout = Layout::from_pref(
            preferences
                .values
                .get(LAYOUT_PREF)
                .and_then(|value| value.as_str()),
        );
        std::mem::replace(&mut self.layout, layout) != layout
    }

    /// 用户切换布局：立即生效并写入设备本地偏好。
    pub(crate) fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if self.layout == layout {
            return;
        }
        self.layout = layout;
        (self.host.set_layout)(layout.pref_value(), cx);
        cx.notify();
    }

    /// 账号变化：账号相关的一切（额度、任务、在途请求）作废，页面可见时立刻重载。
    /// 同一账号重复推送不动。返回是否变化。
    fn set_account(&mut self, user: Option<String>, cx: &mut Context<Self>) -> bool {
        let account = user.map_or(Account::SignedOut, Account::SignedIn);
        if self.account == account {
            return false;
        }
        self.account = account;
        self.reset_account_data();
        if (self.host.page_active)(cx) {
            self.start_refresh(Refresh::Full, cx);
        }
        self.sync_timers(cx);
        true
    }

    fn reset_account_data(&mut self) {
        // 作废切换账号或关闭入口前的在途响应。
        self.account_epoch += 1;
        self.quota = None;
        self.list.clear();
        self.progress.clear();
        self.selection.clear();
        self.refreshing = false;
        self.refresh_after_creation_pending = false;
        self.loading_more = false;
        self.creating = false;
        self.deleting.clear();
        self.fetching.clear();
        self.tail_refreshing.clear();
        self.gate = match self.account {
            Account::SignedIn(_) | Account::Unknown => Gate::Loading,
            Account::SignedOut => Gate::SignedOut,
        };
        self.picking_torrent = false;
    }

    /// 路由被激活（进入页面）。
    pub fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_visible = window.is_visible();
        self.touch_clock();
        // 进入页面即接管焦点，全选 / 删除等快捷键不必先点一下列表。
        self.focus_handle.focus(window, cx);
        self.start_refresh(Refresh::Full, cx);
        self.sync_timers(cx);
    }

    /// 窗口可见性变化。轮询在窗口不可见（最小化、被其他窗口完全遮挡）时停下，列表停在旧数据上；
    /// 重新可见时先立即补一次刷新再恢复轮询，不让用户对着过期状态等一个轮询间隔。距上次刷新
    /// 不足一个轮询间隔时不补，避免遮挡状态来回切换时连发请求。
    fn visibility_changed(&mut self, visible: bool, cx: &mut Context<Self>) {
        let shown = visible && !self.window_visible;
        self.window_visible = visible;
        if shown
            && self.poll_wanted(cx)
            && self
                .last_refresh
                .is_none_or(|at| at.elapsed() >= POLL_INTERVAL)
        {
            self.start_refresh(Refresh::Poll, cx);
        }
        self.sync_timers(cx);
    }

    /// 刷新渲染用的时间。
    fn touch_clock(&mut self) {
        self.now = local_now();
        self.clock = Instant::now();
    }

    // ───────────────────────── 加载 ─────────────────────────

    pub(crate) fn refresh_clicked(&mut self, cx: &mut Context<Self>) {
        self.start_refresh(Refresh::Manual, cx);
    }

    pub(crate) fn refresh_after_creation(&mut self, uncertain: bool, cx: &mut Context<Self>) {
        self.refresh_quota(cx);
        if uncertain {
            if self.refreshing {
                self.refresh_after_creation_pending = true;
            } else if self.gate == Gate::Ready {
                self.start_refresh(Refresh::Poll, cx);
            }
        }
    }

    pub(crate) fn start_refresh(&mut self, kind: Refresh, cx: &mut Context<Self>) {
        if !self.can_request() || !matches!(self.account, Account::SignedIn(_)) || self.refreshing {
            return;
        }
        self.refreshing = true;
        self.last_refresh = Some(Instant::now());
        self.touch_clock();
        let epoch = self.account_epoch;
        let port = Arc::clone(&self.port);
        let before = self.list.active_ids();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let fetched = fetch_first_page(port, kind != Refresh::Poll).await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.refreshing = false;
                this.apply_refresh(fetched, &before, kind, cx);
                if std::mem::take(&mut this.refresh_after_creation_pending)
                    && this.gate == Gate::Ready
                {
                    this.start_refresh(Refresh::Poll, cx);
                }
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn apply_refresh(
        &mut self,
        fetched: Fetched,
        before: &HashSet<String>,
        kind: Refresh,
        cx: &mut Context<Self>,
    ) {
        if let Some(result) = fetched.quota {
            match result {
                Ok(quota) => {
                    if !self.apply_quota(quota) {
                        self.list_changed(cx);
                        cx.notify();
                        return;
                    }
                }
                Err(error) => {
                    self.apply_failure(&error, kind, cx);
                    return;
                }
            }
        }
        let mut stale = Vec::new();
        match fetched.page {
            Some(Ok(page)) => {
                if !page.signed_in {
                    self.gate = Gate::SignedOut;
                    self.list.clear();
                    self.list_changed(cx);
                    cx.notify();
                    return;
                }
                stale = self.list.merge_first_page(page);
                self.gate = Gate::Ready;
                // 任务由未结束变结束：额度占用随之变化。
                if kind == Refresh::Poll && self.list.any_finished_since(before) {
                    self.refresh_quota(cx);
                }
            }
            Some(Err(error)) => {
                self.apply_failure(&error, kind, cx);
                return;
            }
            None => {}
        }
        self.list_changed(cx);
        cx.notify();
        self.refresh_tail(stale, cx);
    }

    /// 记下额度并据此决定页面状态；返回「已登录且已开通」（可以继续看任务）。
    fn apply_quota(&mut self, quota: OfflineQuotaDto) -> bool {
        let usable = quota.signed_in && quota.enabled;
        if !quota.signed_in {
            self.gate = Gate::SignedOut;
        } else if !quota.enabled {
            self.gate = Gate::Disabled;
        }
        if !usable {
            self.list.clear();
        }
        self.quota = Some(quota);
        usable
    }

    /// 一次请求失败：未登录 / 未开通改页面状态；其余在没有数据时显示加载失败，手动刷新时弹提示。
    pub(crate) fn apply_failure(
        &mut self,
        error: &RpcErrorData,
        kind: Refresh,
        cx: &mut Context<Self>,
    ) {
        if errors::is_signed_out(error) {
            self.gate = Gate::SignedOut;
            self.list.clear();
        } else if errors::is_disabled(error) {
            self.gate = Gate::Disabled;
            self.list.clear();
        } else {
            let key = errors::error_key(error);
            if matches!(self.gate, Gate::Loading | Gate::Failed(_)) {
                self.gate = Gate::Failed(key);
            } else if kind == Refresh::Manual {
                let message = self.t(key, cx);
                self.toast(toast::error(message), cx);
            } else {
                log::debug!("offline refresh failed ({kind:?}): {error:?}");
            }
        }
        self.list_changed(cx);
        cx.notify();
    }

    /// 只重拉额度（新建 / 删除 / 任务结束后占用变化）。
    pub(crate) fn refresh_quota(&mut self, cx: &mut Context<Self>) {
        if !self.can_request() || !matches!(self.account, Account::SignedIn(_)) {
            return;
        }
        let epoch = self.account_epoch;
        let port = Arc::clone(&self.port);
        cx.spawn(async move |this, cx| {
            let result = port.quota().await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                match result {
                    Ok(quota) => {
                        this.apply_quota(quota);
                    }
                    Err(error) => this.apply_failure(&error, Refresh::Poll, cx),
                }
                cx.notify();
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    /// 第一页刷新不到的未结束任务（已翻出的后续页里的）：逐个拉详情补刷新，进度与阶段才不会停在
    /// 旧值。每个任务一次请求、互相并发；同一任务上一次还没回来就不重复发。
    fn refresh_tail(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        if !self.can_request() {
            return;
        }
        let epoch = self.account_epoch;
        for id in ids {
            if !self.tail_refreshing.insert(id.clone()) {
                continue;
            }
            let future = self.port.get(id.clone());
            cx.spawn(async move |this, cx| {
                let result = future.await;
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.account_epoch != epoch {
                        return;
                    }
                    this.tail_refreshing.remove(&id);
                    this.apply_tail_task(&id, result, cx);
                }) else {
                    // 页面已释放，停止回写。
                    return;
                };
            })
            .detach();
        }
    }

    fn apply_tail_task(
        &mut self,
        id: &str,
        result: Result<OfflineTaskDto, RpcErrorData>,
        cx: &mut Context<Self>,
    ) {
        let changed = match result {
            Ok(task) => self.list.refresh_existing(task),
            Err(error) if errors::is_not_found(&error) => self.list.remove(id),
            Err(error) => {
                log::debug!("offline task refresh failed ({id}): {error:?}");
                false
            }
        };
        if !changed {
            return;
        }
        // 这个任务进来时是未结束的：现在结束（或已被删除）就顺带刷新额度占用。
        if self
            .list
            .find(id)
            .is_none_or(|task| task.phase.is_terminal())
        {
            self.refresh_quota(cx);
        }
        self.list_changed(cx);
        cx.notify();
    }

    /// 翻下一页。
    pub(crate) fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(cursor) = self.list.next_cursor.clone() else {
            return;
        };
        if self.loading_more || !self.can_request() {
            return;
        }
        self.loading_more = true;
        let epoch = self.account_epoch;
        let port = Arc::clone(&self.port);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = port
                .list(OfflineListParams {
                    cursor: Some(cursor),
                    limit: Some(PAGE_SIZE),
                })
                .await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.loading_more = false;
                match result {
                    Ok(page) => {
                        this.list.append_page(page);
                        this.list_changed(cx);
                    }
                    Err(error) => this.apply_failure(&error, Refresh::Manual, cx),
                }
                cx.notify();
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    // ───────────────────────── 列表变化 / 轮询 / 本地重绘 ─────────────────────────

    /// 任务列表变了（合并、新建、删除、清空）：同步进度样本与选择，并重新决定要不要挂计时器。
    pub(crate) fn list_changed(&mut self, cx: &mut Context<Self>) {
        self.touch_clock();
        self.progress.sync(&self.list.items, self.clock);
        self.prune_selection();
        self.sync_timers(cx);
    }

    fn sync_timers(&mut self, cx: &mut Context<Self>) {
        self.ensure_polling(cx);
        self.sync_ticker(cx);
    }

    fn poll_wanted(&self, cx: &App) -> bool {
        self.can_request()
            && self.window_visible
            && self.gate == Gate::Ready
            && self.list.has_active()
            && (self.host.page_active)(cx)
    }

    /// 满足轮询条件且还没在轮询时挂上定时器；条件不再满足时下一次触发自行退出。
    pub(crate) fn ensure_polling(&mut self, cx: &mut Context<Self>) {
        if self.polling || !self.poll_wanted(cx) {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let Ok(keep_going) = this.update(cx, |this, cx| {
                    if this.poll_wanted(cx) {
                        this.start_refresh(Refresh::Poll, cx);
                        true
                    } else {
                        this.polling = false;
                        false
                    }
                }) else {
                    // 页面已释放，结束轮询。
                    return;
                };
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    /// 本地重绘间隔：页面可见且有下载在走 → 每秒；否则有保留倒计时 → 30 秒；否则不挂。
    fn tick_wanted(&self, cx: &App) -> Option<Duration> {
        if self.gate != Gate::Ready || !self.window_visible || !(self.host.page_active)(cx) {
            return None;
        }
        if self.progress.is_live() {
            Some(LIVE_TICK)
        } else if self.list.has_countdown() {
            Some(COUNTDOWN_TICK)
        } else {
            None
        }
    }

    /// 按当前需要挂 / 换 / 停本地重绘定时器；每个定时器带代数，旧的下次触发时自行退出。
    fn sync_ticker(&mut self, cx: &mut Context<Self>) {
        let wanted = self.tick_wanted(cx);
        if wanted == self.ticker {
            return;
        }
        self.tick_generation = self.tick_generation.wrapping_add(1);
        self.ticker = wanted;
        let Some(interval) = wanted else {
            return;
        };
        let generation = self.tick_generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let Ok(keep_going) = this.update(cx, |this, cx| {
                    if this.tick_generation != generation {
                        return false;
                    }
                    this.touch_clock();
                    cx.notify();
                    if this.tick_wanted(cx) == Some(interval) {
                        true
                    } else {
                        // 条件变了：交给 sync_ticker 重新决定（换间隔或停掉）。
                        this.ticker = None;
                        this.sync_ticker(cx);
                        false
                    }
                }) else {
                    // 页面已释放，结束计时。
                    return;
                };
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    // ───────────────────────── 输入框 ─────────────────────────

    fn input_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        self.analysis = analyze(&text);
        if text.trim().is_empty() {
            self.show_invalid = false;
        }
        cx.notify();
    }

    fn input_blurred(&mut self, cx: &mut Context<Self>) {
        if !self.analysis.invalid.is_empty() && !self.show_invalid {
            self.show_invalid = true;
            cx.notify();
        }
    }

    // ───────────────────────── 提示 ─────────────────────────

    pub(crate) fn can_request(&self) -> bool {
        self.feature_visible && !self.stale
    }

    /// 推一条提示；延后到当前更新结束，调用方可以在任何上下文里用。
    pub(crate) fn toast(&self, notification: Notification, cx: &mut Context<Self>) {
        let handle = self.window;
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            if let Err(error) = handle.update(cx, |_, window, cx| {
                let visible = view
                    .upgrade()
                    .is_some_and(|view| view.read(cx).feature_visible);
                if !visible {
                    return;
                }
                window.push_notification(notification, cx);
            }) {
                log::debug!("offline toast dropped, window released: {error:#}");
            }
        });
    }

    pub(crate) fn toast_for(&self, tone: Tone, message: SharedString) -> Notification {
        match tone {
            Tone::Success => toast::success(message),
            Tone::Info => toast::info(message),
            Tone::Warning => toast::warning(message),
            Tone::Error => toast::error(message),
        }
    }
}

/// 页面根焦点：宿主切到本页时据此聚焦。
impl Focusable for OfflineView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// 额度 + 第一页（`with_quota` 为假时只拉第一页）。额度表明未登录 / 未开通时不再拉任务。
async fn fetch_first_page(port: Arc<dyn OfflinePort>, with_quota: bool) -> Fetched {
    let mut fetched = Fetched {
        quota: None,
        page: None,
    };
    if with_quota {
        let quota = port.quota().await;
        let usable = quota
            .as_ref()
            .is_ok_and(|quota| quota.signed_in && quota.enabled);
        fetched.quota = Some(quota);
        if !usable {
            return fetched;
        }
    }
    fetched.page = Some(
        port.list(OfflineListParams {
            cursor: None,
            limit: Some(PAGE_SIZE),
        })
        .await,
    );
    fetched
}
