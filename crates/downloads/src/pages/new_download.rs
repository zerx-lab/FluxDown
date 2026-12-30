//! 「新建下载」表单：字段、校验与提交；纯规则见 [`crate::model::new_download`]。
//!
//! 浏览器扩展 / NMH 的外部捕获也在本表单确认：捕获条目以链接行呈现（可与手填链接混合），
//! 提交时经 `agent.capture.resolve` 确认，Cookie / 请求头 / 请求体等上下文由 agent 合并；
//! 未确认的捕获在窗口关闭时一并忽略。

mod advanced;
mod category;
mod draft_feedback;
mod duplicate;
mod file_card;
mod hints;
mod names;
mod preview;
mod probe;
mod recording;
mod url_rule;
mod window_fit;

use draft_feedback::DraftPreflight;
use duplicate::DuplicateHint;
use fluxdown_ui_components::toast;
use hints::HintAutofill;
use probe::{LinkProbe, RenameEdit};

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use crate::{
    components::selection_bar::{batch_link_info_text, save_task_info, task_info_header},
    controller::{
        CATEGORY_SAVE_DIR_HISTORY_PREF, DownloadsCommand, DownloadsPort, DownloadsResult,
        LAST_CATEGORY_MODE_PREF, LAST_DOWNLOAD_TARGET_PREF, LAST_SAVE_DIR_PREF,
        REMEMBER_LAST_SAVE_DIR_PREF, REMEMBER_LAST_TARGET_PREF, SAVE_DIR_HISTORY_ENABLED_PREF,
        SAVE_DIR_HISTORY_PREF,
    },
    model::{
        aria2c::{FieldFill, plan_field_fill},
        devices::{DeviceEntry, DeviceKind, DispatchTarget, other_devices, resolve_target},
        dispatch::{RemoteDirCheck, check_remote_save_dir},
        new_download::{
            BuiltRequests, CaptureNameChoice, DEFAULT_HASH_ALGORITHM, DraftOptions, MAX_THREADS,
            OfflineDraft, ProxyChoice, SubfolderError, ThreadChoice, UA_PRESET_CUSTOM,
            UA_PRESET_DEFAULT, UrlEntry, append_entries, append_entries_tracking_prefills,
            build_offline_items, build_remote_items, build_requests, capture_entry,
            capture_task_request, captured_referrer, check_subfolder, checksum_spec,
            custom_segments, detect_ua_preset, is_http_link, manual_proxy_url, parse_entries,
            parse_manual_input, remove_resolved_capture_lines, retain_literal_urls,
            suggested_subfolder, ua_preset_value,
        },
        save_dir_category::{
            CategoryMode, NewDownloadCategory, category_mode_preference, category_options,
            restore_category_mode, save_dir_untouched,
        },
        save_dir_history::{
            CategorySaveDirHistory, read_category_save_dir_history, read_save_dir_history,
            record_category_save_dir, record_save_dir, save_dir_choices,
        },
        url_range::UrlRangeExpansion,
    },
    strings::NewDownloadStrings,
    submission::{
        CapturedTask, NewDownloadSubmission, OfflineItem, RemoteSubmission, TorrentFileOptions,
    },
};
use fluxdown_protocol::{
    AgentSnapshot, CloudDevice, LinkDeviceInfo, PendingCaptureDto, QueueDto, SiteAuthCredentialDto,
};
use fluxdown_ui_components::{
    ControlExt as _, FluxIcon, IconControlExt as _, card, field_error, field_hint, field_label,
    form, form_field, input_with_action, option_row, segmented_tabs, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{Pane, active_theme};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Div, Entity,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Window, canvas, deferred, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, Icon, Sizable as _, Size, ThemeStyled as _, WindowExt as _,
    button::{Button, ButtonVariants as _, DropdownButton},
    h_flex,
    input::{
        Input, InputEditsEvent, InputEvent, InputState, Rope, RopeExt as _, Textarea, TextareaState,
    },
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    switch::Switch,
    v_flex,
};

/// 页脚「下载到」触发器最大宽度（超长设备名省略）。
const TARGET_PICKER_MAX_WIDTH: f32 = 220.;
/// 链接停止变化多久后才查询站点凭据（逐键输入时不逐字符发 RPC）。
const SITE_AUTH_LOOKUP_DEBOUNCE: Duration = Duration::from_millis(250);
/// 保存目录历史下拉的最大高度（超出滚动）。
const SAVE_DIR_MENU_MAX_HEIGHT: f32 = 320.;

/// 队列下拉候选（显示名由表单按内置队列本地化）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDownloadQueue {
    pub id: String,
    pub name: String,
    pub default_user_agent: String,
}

impl From<&QueueDto> for NewDownloadQueue {
    fn from(queue: &QueueDto) -> Self {
        Self {
            id: queue.queue_id.clone(),
            name: queue.name.clone(),
            default_user_agent: queue.default_user_agent.clone(),
        }
    }
}

/// 表单打开时的环境快照：默认值与下拉候选，由宿主从 daemon 快照 / 偏好投影。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewDownloadContext {
    /// 保存目录初值（沿用上次 / 全局默认）。
    pub save_dir: String,
    /// 保存目录历史（最新在前）；`None` = 偏好关闭，不列出也不记录。
    pub save_dir_history: Option<Vec<String>>,
    /// 按分类记住的手动保存目录（与历史同一开关）；`None` = 偏好关闭，不列出也不记录。
    pub category_save_dir_history: Option<CategorySaveDirHistory>,
    /// 「开始下载」默认落入的队列。
    pub queue_id: String,
    /// 线程数初值；0 = 自动。
    pub segments: i32,
    /// 队列清单（快照顺序）。
    pub queues: Vec<NewDownloadQueue>,
    /// User-Agent used by the daemon's link probe, which does not select a queue.
    pub global_user_agent: String,
    /// 全局手动代理 URL；空 = 未配置（对应下拉项置灰）。
    pub manual_proxy_url: String,
    /// 预填链接（拖放）。
    pub initial_urls: Vec<String>,
    /// 默认目录下的授权路由；空规则仍允许插件归档。`None` 表示明确停用路由。
    pub category_route: Option<fluxdown_protocol::CategoryRouteDto>,
    pub category_options: Vec<NewDownloadCategory>,
    /// Device-local reusable User-Agent values shared across download forms.
    pub user_agent_presets: Vec<fluxdown_protocol::user_agent_presets::UserAgentPreset>,
    /// Last explicitly chosen category mode, restored when opening the form.
    pub initial_category_mode: Option<String>,
    /// 偏好 `custom_categories` 的原始列表（快捷添加网址规则时在其上追加再整体写回）。
    pub custom_categories: Vec<fluxdown_protocol::CustomCategoryDto>,
    /// 「下载到」候选：账号其他设备 + 已配对设备（本机始终可选，不在其中）；空 = 不显示选择器。
    pub targets: Vec<DeviceEntry>,
    /// 「下载到」初值：侧栏当前选中的设备 > 上次的目标（须开启 `download.remember_last_target`）>
    /// 本机（目标已不存在则回退）。
    pub target: DispatchTarget,
    /// 「下载到」可选「云端离线下载」：agent 支持离线下载且已登录 FluxCloud（宿主经
    /// [`NewDownloadView::set_offline_available`] 随会话更新）。
    pub offline_available: bool,
}

/// 从 agent 快照投影「新建下载」环境（无主窗口时的外部捕获确认、菜单入口共用规则）。
#[must_use]
pub fn new_download_context_from_snapshot(snapshot: &AgentSnapshot) -> NewDownloadContext {
    build_new_download_context(
        &snapshot.daemon.config.values,
        &snapshot.daemon.runtime_stats.save_dir,
        &snapshot.preferences.values,
        &snapshot.daemon.queues,
        None,
        None,
        new_download_targets(
            &snapshot.cloud_devices,
            &snapshot.linked_devices,
            snapshot.cloud_connection.state == fluxdown_protocol::CloudConnectionState::Connected,
            true,
        ),
    )
}

/// 「下载到」候选设备（云账号其他设备 + 已配对设备；名册里的本机、重复 id 已剔除，同名
/// 设备已追加短码）。
#[must_use]
pub fn new_download_targets(
    cloud: &[CloudDevice],
    linked: &[LinkDeviceInfo],
    cloud_current: bool,
    service_current: bool,
) -> Vec<DeviceEntry> {
    other_devices(cloud, linked, cloud_current, service_current)
}

/// 偏好 `remember_last_save_dir` 开启且有记录时沿用上次目录，否则用全局
/// 默认（`default_save_dir`，空则 daemon 运行时目录）；队列优先 `selected_queue`，其次配置
/// `default_queue_id`，最后主队列；线程数优先队列 `default_segments`，其次全局配置。
/// 「下载到」优先侧栏当前选中的设备（`selected_device`：`local` = 本机，`all` 与已不存在的设备
/// 不参与），其次上次目标记忆（仅偏好 `download.remember_last_target` 开启时），最后本机。
pub(crate) fn build_new_download_context(
    config: &BTreeMap<String, String>,
    runtime_save_dir: &str,
    preferences: &BTreeMap<String, serde_json::Value>,
    queues: &[QueueDto],
    selected_queue: Option<&str>,
    selected_device: Option<&str>,
    targets: Vec<DeviceEntry>,
) -> NewDownloadContext {
    let config_str = |key: &str| config.get(key).map_or("", |value| value.trim());
    let remember = preferences
        .get(REMEMBER_LAST_SAVE_DIR_PREF)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let last_save_dir = preferences
        .get(LAST_SAVE_DIR_PREF)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let default_save_dir = match config_str("default_save_dir") {
        "" => runtime_save_dir,
        configured => configured,
    };
    let save_dir = if remember && !last_save_dir.is_empty() {
        last_save_dir
    } else {
        default_save_dir
    };
    let queue_id = selected_queue.unwrap_or_else(|| match config_str("default_queue_id") {
        "" => fluxdown_protocol::MAIN_QUEUE_ID,
        configured => configured,
    });
    let queue_segments = queues
        .iter()
        .find(|queue| queue.queue_id == queue_id)
        .map_or(0, |queue| queue.default_segments);
    let segments = if queue_segments > 0 {
        queue_segments
    } else {
        config_str("default_segments").parse::<i32>().unwrap_or(0)
    };
    let history_enabled = preferences
        .get(SAVE_DIR_HISTORY_ENABLED_PREF)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let save_dir_history =
        history_enabled.then(|| read_save_dir_history(preferences.get(SAVE_DIR_HISTORY_PREF)));
    let category_save_dir_history = history_enabled
        .then(|| read_category_save_dir_history(preferences.get(CATEGORY_SAVE_DIR_HISTORY_PREF)));
    // 「下载到」初值：侧栏选中设备 > 上次目标记忆（仅 `download.remember_last_target` 开启时，
    // 缺省关闭）> 本机。`link:<fp>` 已挂接到云条目时解析为该云条目；目标已不存在则回退本机。
    let remember_target = preferences
        .get(REMEMBER_LAST_TARGET_PREF)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let remembered_target = || {
        if !remember_target {
            return None;
        }
        preferences
            .get(LAST_DOWNLOAD_TARGET_PREF)
            .and_then(serde_json::Value::as_str)
            .and_then(DispatchTarget::from_pref)
            .and_then(|target| resolve_target(target, &targets))
    };
    let target = selected_device
        .and_then(|id| match id {
            crate::model::SidebarSelection::LOCAL_DEVICE => Some(DispatchTarget::Local),
            crate::model::SidebarSelection::ALL_DEVICES => None,
            id => resolve_target(DispatchTarget::Cloud(id.to_owned()), &targets),
        })
        .or_else(remembered_target)
        .unwrap_or_default();
    let categories = fluxdown_protocol::CustomCategoryDto::from_preference(
        preferences.get(fluxdown_protocol::CUSTOM_CATEGORIES_PREF_KEY),
    );
    let category_options = category_options(&categories);
    NewDownloadContext {
        save_dir: save_dir.to_owned(),
        save_dir_history,
        category_save_dir_history,
        queue_id: queue_id.to_owned(),
        segments,
        queues: queues.iter().map(NewDownloadQueue::from).collect(),
        global_user_agent: config.get("global_user_agent").cloned().unwrap_or_default(),
        manual_proxy_url: manual_proxy_url(config),
        category_route: fluxdown_protocol::CategoryRouteDto::from_categories(&categories),
        category_options: category_options.clone(),
        user_agent_presets: fluxdown_protocol::user_agent_presets::from_preference(
            preferences.get(fluxdown_protocol::user_agent_presets::PREF_KEY),
        ),
        initial_category_mode: preferences
            .get(LAST_CATEGORY_MODE_PREF)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        custom_categories: categories,
        initial_urls: Vec::new(),
        targets,
        target,
        offline_available: false,
    }
}

/// 「自定义线程数」输入框的初值：默认分段数大于 0 时预填，否则留空。
fn custom_threads_text(segments: i32) -> String {
    if segments > 0 {
        segments.to_string()
    } else {
        String::new()
    }
}

/// 新建下载对话框的提交回调。
pub type NewDownloadSubmit = Rc<dyn Fn(NewDownloadSubmission, &mut Window, &mut App)>;

/// 「下载到 → 云端离线下载」的提交回调：逐条链接（单条时带用户改过的文件名；http(s) 链接带取源
/// 请求上下文与外部捕获事务），由宿主交给离线下载能力新建云端任务。
pub type NewDownloadOfflineSubmit = Rc<dyn Fn(Vec<OfflineItem>, &mut Window, &mut App)>;

/// 云端离线下载接受的链接形状：http(s) 直链（不含 HLS / DASH 分段清单）与磁力（与离线下载页
/// 输入框同一规则；能否真正下载由云端判定）。
fn offline_link_supported(url: &str) -> bool {
    let has_prefix = |prefix: &str| {
        url.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if has_prefix("magnet:") {
        return true;
    }
    let Some(rest) = ["http://", "https://"]
        .into_iter()
        .find(|prefix| has_prefix(prefix))
        .and_then(|prefix| url.get(prefix.len()..))
    else {
        return false;
    };
    !is_segmented_manifest_path(rest)
}

/// `scheme://` 之后的部分：主机之后的路径（忽略查询串与片段，大小写不敏感）以 `.m3u8` / `.m3u` /
/// `.mpd` 结尾，是云端取不到完整文件的分段流清单。
fn is_segmented_manifest_path(after_scheme: &str) -> bool {
    const SUFFIXES: [&str; 3] = [".m3u8", ".m3u", ".mpd"];
    // `?` / `#` 排在第一个 `/` 之前说明没有路径。
    let Some(tail) = after_scheme
        .find(['/', '?', '#'])
        .and_then(|at| after_scheme.get(at..))
    else {
        return false;
    };
    let path = tail.split(['?', '#']).next().unwrap_or_default().as_bytes();
    SUFFIXES.iter().any(|suffix| {
        path.len()
            .checked_sub(suffix.len())
            .and_then(|start| path.get(start..))
            .is_some_and(|end| end.eq_ignore_ascii_case(suffix.as_bytes()))
    })
}

struct HeaderRow {
    id: usize,
    key: Entity<InputState>,
    value: Entity<InputState>,
}

/// HTTP 认证框的站点凭据自动回填状态。
#[derive(Default)]
struct AuthAutofill {
    /// 两框当前值来自站点凭据自动回填（链接换站点时可被更新 / 清空）。
    filled: bool,
    /// 用户手动编辑过认证框：此后本表单不再自动覆盖。
    dirty: bool,
    /// 当前回填目标链接（单条 http(s) 且不沿用浏览器认证时才有）。
    target: Option<String>,
    /// Matches the current target even after the user changes the autofilled fields.
    /// None means the request context is still unknown.
    has_saved_credential: Option<bool>,
}

enum CaptureLookup {
    ByUrl,
    // Preview already chose an exact capture, or explicitly had none.
    Preview(Option<String>),
}

struct SubfolderDestination {
    path: String,
    category_mode: CategoryMode,
}

/// 独立窗口承载的「新建下载」表单。
///
/// 提交或取消都会关闭自身所在窗口（「打开种子文件」只提交种子：表单里还有待处理链接时
/// 窗口保留，链接原样留在表单中）；任务创建失败的提示由宿主展示。视图释放时仍未确认的
/// 外部捕获由宿主经 [`Self::take_captures`] 取走并忽略。
// 清单预解析与返回保留本表单实体，取消不会触发建任务。
pub struct NewDownloadView {
    strings: NewDownloadStrings,
    translator: Entity<Translator>,
    preview_gate: crate::model::preview::PreviewGate,
    preview_request: Option<preview::PendingPreview>,
    manifest: Option<Entity<crate::pages::manifest::ManifestView>>,
    context: NewDownloadContext,
    port: Arc<dyn DownloadsPort>,
    on_submit: NewDownloadSubmit,
    urls: Entity<TextareaState>,
    /// A separate editor has no batch parsing, probe subscriptions or shared undo history.
    recording_url: Option<Entity<TextareaState>>,
    entries: Vec<UrlEntry>,
    ranges: UrlRangeExpansion,
    /// 可能被误识别成模板的外部链接（捕获、TXT 或拖入），只按字面提交。
    literal_urls: HashSet<String>,
    /// Byte ranges of untouched capture-generated URLs and their optional `out=` lines.
    capture_name_prefills: Vec<Range<usize>>,
    /// 尚未确认 / 忽略的外部捕获；按 URL 与链接行对应。
    captures: Vec<PendingCaptureDto>,
    /// Rows discarded after a manifest submission; the host still releases their transactions.
    discarded_captures: Vec<PendingCaptureDto>,
    save_dir: Entity<InputState>,
    use_subfolder: bool,
    checking_subfolder: bool,
    threads: ThreadChoice,
    custom_threads: Entity<InputState>,
    rename: Entity<InputState>,
    rename_edit: RenameEdit,
    capture_names: HashMap<String, SharedString>,
    advanced_open: bool,
    http_user: Entity<InputState>,
    http_password: Entity<InputState>,
    save_site_auth: bool,
    auth_autofill: AuthAutofill,
    hint_fill: HintAutofill,
    /// 链接预探测（#402）：文件名 / 大小提示，并把探测名预填进「文件名」输入框供编辑。
    probe: LinkProbe,
    duplicate_hint: DuplicateHint,
    preflight: DraftPreflight,
    proxy_choice: ProxyChoice,
    custom_proxy: Entity<InputState>,
    ignore_tls_errors: bool,
    ua_preset: String,
    user_agent: Entity<InputState>,
    cookie: Entity<TextareaState>,
    referrer: Entity<InputState>,
    /// 上次自动带入「来源页」的捕获来源页（`plan_field_fill` 的回填记录）；`None` = 没带入过。
    referrer_filled: Option<String>,
    /// 上一次处理过的捕获来源页：不变时不重复处理，用户清空带入值后不会被无关输入填回。
    referrer_hint: String,
    hash_algorithm: &'static str,
    checksum: Entity<InputState>,
    headers: Vec<HeaderRow>,
    header_seq: usize,
    picking: bool,
    /// 「下载到」当前目标。规则推断的设备暂不可用时保留其目标，等待用户选择。
    target: DispatchTarget,
    inferred_capture_target: Option<(DispatchTarget, DispatchTarget)>,
    target_edited: bool,
    capture_groups_remaining: usize,
    /// 下载方式选了云端离线下载（此时 `target` 保留设备选择，切回直接下载时沿用）。
    offline: bool,
    on_offline_submit: Option<NewDownloadOfflineSubmit>,
    /// 远端保存目录（与本机 `save_dir` 各自保留，来回切换目标不互相覆盖）；
    /// 空 = 使用目标设备默认目录。
    remote_save_dir: Entity<InputState>,
    /// 保存目录历史下拉是否展开（按下输入框展开，点外部 / 选中 / 打开目录选择器收起）。
    save_dir_menu_open: bool,
    /// 保存目录组合框上一帧的窗口坐标，用于判定外部点击是否落在输入框上。
    save_dir_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// 窗口高度贴合表单内容的探针状态。
    height_fit: Rc<window_fit::HeightFit>,
    /// 保存目录的分类模式（默认自动）。
    category_mode: CategoryMode,
    /// Whether the user explicitly changed the category mode in this form.
    category_mode_touched: bool,
    /// 表单上一次写入目录框的值（自动跟随 / 切换分类模式 / 捕获带来的系统目录）：目录框仍
    /// 等于它说明用户没手动改过——自动模式据此继续跟随、提交时才挂分类路由。
    category_written_dir: Option<String>,
    /// 用户手动编辑过目录时禁止提交分类路由；重新选择「自动」可恢复。
    category_dir_manually_edited: bool,
    /// 自动模式按当前输入预测出的分类目录（触发器显示命中分类）；变化时同步更新，渲染只读。
    category_predicted: Option<String>,
}

type DuplicateScope = fn(&App) -> Option<(&[fluxdown_protocol::TaskDto], &str)>;

impl NewDownloadView {
    /// 创建表单并聚焦链接输入框。`port` 用于站点凭据匹配。
    pub fn new(
        translator: Entity<Translator>,
        context: NewDownloadContext,
        port: Arc<dyn DownloadsPort>,
        on_submit: NewDownloadSubmit,
        duplicate_scope: DuplicateScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let strings = NewDownloadStrings::from_translator(translator.read(cx));
        let urls = cx.new(|cx| {
            TextareaState::new(window, cx)
                .default_value(context.initial_urls.join("\n"))
                .placeholder(strings.url_placeholder.clone())
        });
        let save_dir = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(context.save_dir.clone())
                .placeholder(strings.save_dir_placeholder.clone())
        });
        let custom_threads = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(custom_threads_text(context.segments))
                .placeholder(strings.threads_custom_hint.clone())
                .validate(|text, _| text.chars().all(|c| c.is_ascii_digit()))
        });
        let http_password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(strings.http_auth_password.clone())
        });
        let cookie = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(strings.cookie_placeholder.clone())
        });
        let rename = cx
            .new(|cx| InputState::new(window, cx).placeholder(strings.rename_placeholder.clone()));
        urls.update(cx, |input, cx| input.focus(window, cx));
        let target = if context
            .targets
            .iter()
            .any(|entry| entry.target() == context.target)
        {
            context.target.clone()
        } else {
            DispatchTarget::Local
        };
        let remote_placeholder = context
            .targets
            .iter()
            .find(|entry| entry.target() == target)
            .map_or_else(
                || strings.remote_dir_placeholder(None),
                |entry| strings.remote_dir_placeholder(entry.default_save_dir.as_deref()),
            );
        let remote_save_dir =
            cx.new(|cx| InputState::new(window, cx).placeholder(remote_placeholder));

        let category_mode = restore_category_mode(
            context.initial_category_mode.as_deref(),
            &context.category_options,
        );
        let literal_urls = context
            .initial_urls
            .iter()
            .filter(|url| url.contains('['))
            .cloned()
            .collect();
        let mut this = Self {
            threads: ThreadChoice::from_segments(context.segments),
            rename,
            rename_edit: RenameEdit::Automatic(SharedString::default()),
            capture_names: HashMap::new(),
            http_user: Self::input(strings.http_auth_user.clone(), window, cx),
            referrer: Self::input(strings.referrer_placeholder.clone(), window, cx),
            referrer_filled: None,
            referrer_hint: String::new(),
            custom_proxy: Self::input(strings.proxy_placeholder.clone(), window, cx),
            user_agent: Self::input(strings.user_agent_desc.clone(), window, cx),
            checksum: Self::input(strings.checksum_placeholder.clone(), window, cx),
            probe: LinkProbe::new(),
            duplicate_hint: DuplicateHint::new(duplicate_scope),
            preflight: DraftPreflight::default(),
            strings,
            translator: translator.clone(),
            preview_gate: crate::model::preview::PreviewGate::default(),
            preview_request: None,
            manifest: None,
            context,
            port,
            on_submit,
            urls,
            recording_url: None,
            entries: Vec::new(),
            ranges: UrlRangeExpansion::default(),
            literal_urls,
            capture_name_prefills: Vec::new(),
            captures: Vec::new(),
            discarded_captures: Vec::new(),
            save_dir,
            use_subfolder: false,
            checking_subfolder: false,
            custom_threads,
            advanced_open: false,
            http_password,
            save_site_auth: false,
            auth_autofill: AuthAutofill::default(),
            hint_fill: HintAutofill::default(),
            proxy_choice: ProxyChoice::FollowGlobal,
            ignore_tls_errors: false,
            ua_preset: UA_PRESET_DEFAULT.to_owned(),
            cookie,
            hash_algorithm: DEFAULT_HASH_ALGORITHM,
            headers: Vec::new(),
            header_seq: 0,
            picking: false,
            target,
            inferred_capture_target: None,
            target_edited: false,
            capture_groups_remaining: 0,
            offline: false,
            on_offline_submit: None,
            remote_save_dir,
            save_dir_menu_open: false,
            save_dir_bounds: Rc::default(),
            height_fit: Rc::default(),
            category_mode,
            category_mode_touched: false,
            category_written_dir: None,
            category_dir_manually_edited: false,
            category_predicted: None,
        };
        this.refresh_entries(window, cx);
        if this.category_mode != CategoryMode::Auto {
            this.set_category_mode(this.category_mode.clone(), window, cx);
            this.category_mode_touched = false;
        }
        this.subscribe_inputs(&translator, window, cx);
        this
    }

    /// 接上「云端离线下载」的提交回调；没接时「下载到」里不出现该项。
    #[must_use]
    pub fn with_offline_submit(mut self, on_offline_submit: NewDownloadOfflineSubmit) -> Self {
        self.on_offline_submit = Some(on_offline_submit);
        self
    }

    fn offline_available(&self) -> bool {
        self.context.offline_available && self.on_offline_submit.is_some()
    }

    /// 宿主推送离线下载可用性（登录 / 登出、agent 能力变化）；不可用时已选的离线回退到设备目标。
    pub fn set_offline_available(
        &mut self,
        available: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context.offline_available == available {
            return;
        }
        self.context.offline_available = available;
        if !available && self.offline {
            self.offline = false;
            self.sync_duplicate_hint(window, cx);
            // 回到直连：离线期间没有探测，按当前链接补上。
            self.sync_probe(window, cx);
        }
        cx.notify();
    }

    fn input(
        placeholder: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
    }

    /// 文案随语言切换（含输入框占位：它们只在创建时取一次文案）；链接文本每次变化重新解析
    /// （驱动计数 / 批量态 / 按钮可用性），⌘/Ctrl+Enter 提交；单行输入框 Enter 提交；UA 手动
    /// 编辑时反推预设。
    fn subscribe_inputs(
        &self,
        translator: &Entity<Translator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.observe_in(translator, window, |this, translator, window, cx| {
            this.strings = NewDownloadStrings::from_translator(translator.read(cx));
            this.refresh_placeholders(window, cx);
            cx.notify();
        })
        .detach();
        cx.subscribe_in(
            &self.urls,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: true, ..
                } = event
                {
                    this.submit(false, None, window, cx);
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &self.urls,
            window,
            |this, _, event: &InputEditsEvent, window, cx| {
                this.urls_edited(event, window, cx);
            },
        )
        .detach();
        for input in [
            &self.save_dir,
            &self.remote_save_dir,
            &self.custom_threads,
            &self.referrer,
        ] {
            cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { shift: false, .. } => {
                        this.submit(false, None, window, cx);
                    }
                    _ => {}
                },
            )
            .detach();
        }
        cx.subscribe_in(
            &self.referrer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    this.sync_category(window, cx);
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &self.cookie,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    this.sync_category(window, cx);
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &self.save_dir,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    this.category_dir_manually_edited = true;
                    this.use_subfolder = false;
                    this.sync_preflight(window, cx);
                    cx.notify();
                }
            },
        )
        .detach();
        // Programmatic suggestions use `set_value`, which does not emit Change.
        cx.subscribe_in(
            &self.rename,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.rename_changed(window, cx),
                InputEvent::Blur => this.rename_blurred(window, cx),
                InputEvent::PressEnter { shift: false, .. } => this.submit(false, None, window, cx),
                _ => {}
            },
        )
        .detach();
        cx.subscribe_in(
            &self.user_agent,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    let value = input.read(cx).value();
                    let detected = this
                        .context
                        .user_agent_presets
                        .iter()
                        .position(|preset| preset.value == value.as_ref())
                        .map_or_else(
                            || detect_ua_preset(&value).to_owned(),
                            |index| format!("saved:{index}"),
                        );
                    this.ua_preset = detected;
                    this.sync_category(window, cx);
                    cx.notify();
                }
            },
        )
        .detach();
        // `set_value`（自动回填）不发 Change：这里只会收到用户手动编辑。
        for input in [&self.http_user, &self.http_password] {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    this.auth_autofill.dirty = true;
                    this.auth_autofill.filled = false;
                    this.sync_category(window, cx);
                }
            })
            .detach();
        }
    }

    /// 按当前语言重设全部输入框占位（打开表单时语言可能尚未从偏好恢复）。
    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let strings = &self.strings;
        let inputs = [
            (&self.save_dir, &strings.save_dir_placeholder),
            (&self.custom_threads, &strings.threads_custom_hint),
            (&self.rename, &strings.rename_placeholder),
            (&self.http_user, &strings.http_auth_user),
            (&self.http_password, &strings.http_auth_password),
            (&self.custom_proxy, &strings.proxy_placeholder),
            (&self.user_agent, &strings.user_agent_desc),
            (&self.referrer, &strings.referrer_placeholder),
            (&self.checksum, &strings.checksum_placeholder),
        ]
        .into_iter()
        .chain(self.headers.iter().flat_map(|row| {
            [
                (&row.key, &strings.header_name),
                (&row.value, &strings.header_value),
            ]
        }));
        for (input, placeholder) in inputs {
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder.clone(), window, cx)
            });
        }
        for (textarea, placeholder) in [
            (&self.urls, &strings.url_placeholder),
            (&self.cookie, &strings.cookie_placeholder),
        ] {
            textarea.update(cx, |textarea, cx| {
                textarea.set_placeholder(placeholder.clone(), window, cx)
            });
        }
        self.refresh_remote_placeholder(window, cx);
    }

    fn urls_edited(
        &mut self,
        event: &InputEditsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, text)) = event.edits().last() else {
            return;
        };
        for (edit, snapshot) in event.edits() {
            if self.capture_name_prefills.is_empty() {
                break;
            }
            self.capture_name_prefills.retain_mut(|range| {
                if range.end > edit.start_byte {
                    if range.start < edit.old_end_byte {
                        // An edit to the URL or its generated name makes the entry user-authored.
                        return false;
                    }
                    let start = edit.new_end_byte + (range.start - edit.old_end_byte);
                    *range = start..start + range.len();
                }
                Self::capture_prefill_spans_rows(snapshot, range)
            });
        }
        self.refresh_entries_from(text, window, cx);
    }

    fn capture_prefill_spans_rows(text: &Rope, range: &Range<usize>) -> bool {
        if range.end > text.len()
            || (range.start != 0 && text.chars_at(range.start).reversed().next() != Some('\n'))
        {
            return false;
        }
        let mut after = text.chars_at(range.end);
        match after.next() {
            None | Some('\n') => true,
            Some('\r') => after.next() == Some('\n'),
            _ => false,
        }
    }

    fn refresh_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.urls.read(cx).text().clone();
        self.capture_name_prefills
            .retain(|range| Self::capture_prefill_spans_rows(&text, range));
        self.refresh_entries_from(&text, window, cx);
    }

    fn refresh_entries_from(&mut self, text: &Rope, window: &mut Window, cx: &mut Context<Self>) {
        let value = text.to_string();
        retain_literal_urls(&value, &mut self.literal_urls);
        let mut prefilled_rows = self
            .capture_name_prefills
            .iter()
            .map(|range| {
                (
                    text.offset_to_point(range.start).row,
                    text.offset_to_point(range.end).row,
                )
            })
            .peekable();
        let parsed = parse_manual_input(&value, &self.literal_urls, |row| {
            while prefilled_rows.next_if(|&(_, end)| end < row).is_some() {}
            prefilled_rows
                .peek()
                .is_some_and(|&(start, _)| start <= row)
        });
        self.entries = parsed.entries;
        // Duplicate captures share one editor entry. Use the first pending
        // transaction's name, even if the original entry had no generated out=.
        // Without a pending capture the original name remains an ordinary task hint.
        if !self.capture_name_prefills.is_empty() && !self.captures.is_empty() {
            let mut names = HashMap::with_capacity(self.captures.len());
            for capture in &self.captures {
                names
                    .entry(capture.url.as_str())
                    .or_insert_with(|| capture.file_name.trim());
            }
            for entry in &mut self.entries {
                if entry.file_name_prefilled
                    && let Some(&name) = names.get(entry.url.as_str())
                    && entry.file_name != name
                {
                    name.clone_into(&mut entry.file_name);
                }
            }
        }
        self.ranges = parsed.ranges;
        if let Some(previous) = restore_removed_capture_target(
            &mut self.inferred_capture_target,
            &self.captures,
            &self.entries,
            &self.ranges,
        ) {
            self.target = previous;
            self.refresh_remote_placeholder(window, cx);
        }
        self.sync_site_auth(window, cx);
        self.sync_referrer(&parsed.hints.referrer, window, cx);
        self.sync_hints(parsed.hints, window, cx);
        self.sync_probe(window, cx);
        cx.notify();
    }

    /// 追加外部捕获：未见过的事务按链接行（含 `out=` 文件名）追加到链接框末尾，不改动
    /// 已有文本；表单原本为空时沿用捕获方指定的保存目录。
    pub fn add_captures(
        &mut self,
        captures: Vec<PendingCaptureDto>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fresh = captures
            .into_iter()
            .filter(|capture| {
                !self
                    .captures
                    .iter()
                    .chain(&self.discarded_captures)
                    .any(|known| known.transaction_id == capture.transaction_id)
            })
            .collect::<Vec<_>>();
        if fresh.is_empty() {
            return;
        }
        let current = self.urls.read(cx).value().to_string();
        if current.trim().is_empty()
            && !self.target_edited
            && let Some(first) = fresh.first()
            && let Some(raw_target) = first.suggested_target.as_deref()
            && fresh
                .iter()
                .all(|capture| capture.suggested_target.as_deref() == Some(raw_target))
            && let Some(target) = DispatchTarget::from_pref(raw_target)
        {
            let previous = self
                .inferred_capture_target
                .take()
                .map_or_else(|| self.target.clone(), |(_, previous)| previous);
            self.target = resolve_target(target.clone(), &self.context.targets)
                .unwrap_or_else(|| target.clone());
            self.inferred_capture_target = Some((target, previous));
            self.refresh_remote_placeholder(window, cx);
        }
        if current.trim().is_empty()
            && !self.target_edited
            && fresh.iter().any(|capture| {
                capture.save_dir_explicit
                    || capture.routing_error.as_deref() == Some("captureRoutingContextRequired")
            })
        {
            self.target = DispatchTarget::Local;
            self.refresh_remote_placeholder(window, cx);
        }
        if current.trim().is_empty()
            && !self.category_dir_manually_edited
            && let Some(capture) = fresh.iter().find(|capture| {
                !capture.save_dir.trim().is_empty()
                    && (capture.save_dir_explicit || self.category_mode == CategoryMode::Auto)
            })
        {
            let save_dir = capture.save_dir.trim().to_owned();
            if capture.save_dir_explicit {
                self.category_dir_manually_edited = true;
                self.category_written_dir = None;
            } else {
                self.category_written_dir = Some(save_dir.clone());
            }
            self.save_dir
                .update(cx, |input, cx| input.set_value(save_dir, window, cx));
        }
        // 已存在的同 URL 行也将用于确认这一捕获。
        self.literal_urls.extend(
            fresh
                .iter()
                .filter(|capture| capture.url.contains('['))
                .map(|capture| capture.url.clone()),
        );
        let text = append_entries_tracking_prefills(
            &current,
            fresh
                .iter()
                .map(|capture| capture_entry(&capture.url, &capture.file_name)),
            &mut self.literal_urls,
            Some(&mut self.capture_name_prefills),
        );
        self.urls
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.captures.extend(fresh);
        self.refresh_entries(window, cx);
    }

    /// 宿主在窗口已打开时追加链接（如拖入链接文件）：原文逐字保留，已存在的 URL 跳过。
    pub fn append_urls(&mut self, urls: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.urls.read(cx).value().to_string();
        let text = append_entries(
            &current,
            urls.into_iter().map(|url| UrlEntry {
                url,
                ..UrlEntry::default()
            }),
            &mut self.literal_urls,
        );
        if text == current.trim_end() {
            return;
        }
        self.urls
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.refresh_entries(window, cx);
    }

    /// 同步当前表单；同 URL 的新事务接续该行，其余新事务按原规则追加。
    pub fn reconcile_captures(
        &mut self,
        pending: &[PendingCaptureDto],
        mut fresh: Vec<PendingCaptureDto>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let replacements = fresh
            .extract_if(.., |capture| {
                self.captures.iter().any(|known| known.url == capture.url)
                    && !self
                        .captures
                        .iter()
                        .chain(&self.discarded_captures)
                        .any(|known| known.transaction_id == capture.transaction_id)
            })
            .collect::<Vec<_>>();
        self.captures.extend(replacements);
        self.retain_captures(pending, window, cx);
        if !fresh.is_empty() {
            self.add_captures(fresh, window, cx);
        }
    }

    /// 同步表单内捕获的状态；已消失的捕获不再当普通链接提交（否则可能丢失原请求上下文或重复投递）。
    fn retain_captures(
        &mut self,
        pending: &[PendingCaptureDto],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        let mut removed = HashSet::new();
        self.captures.retain_mut(|capture| {
            let Some(update) = pending
                .iter()
                .find(|pending| pending.transaction_id == capture.transaction_id)
            else {
                changed = true;
                removed.insert(std::mem::take(&mut capture.url));
                return false;
            };
            if *update != *capture {
                capture.clone_from(update);
                changed = true;
            }
            true
        });
        self.discarded_captures.retain(|capture| {
            pending
                .iter()
                .any(|row| row.transaction_id == capture.transaction_id)
        });
        self.capture_names
            .retain(|id, _| pending.iter().any(|capture| &capture.transaction_id == id));
        if !removed.is_empty() {
            // Another pending capture with the same URL still owns this row.
            removed.retain(|url| !self.captures.iter().any(|capture| &capture.url == url));
            let current = self.urls.read(cx).value();
            if let Some(text) =
                remove_resolved_capture_lines(&current, &removed, &mut self.capture_name_prefills)
            {
                self.urls
                    .update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        if changed {
            self.refresh_entries(window, cx);
        }
    }

    fn capture_for(&self, url: &str) -> Option<&PendingCaptureDto> {
        self.captures.iter().find(|capture| capture.url == url)
    }

    fn single_capture(&self) -> Option<&PendingCaptureDto> {
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        self.capture_for(&entry.url)
    }

    /// 「来源页」框只有这一份回填记录：aria2c 命令带 `--referer` / `Referer` 头时用命令的值，
    /// 否则单条捕获链接取捕获的来源页（规则同 aria2c 头部回填：只在框为空 / 仍是上次带入值时
    /// 写，用户填过的绝不覆盖；两者都没有时清掉带入值，批量各捕获由 agent 沿用自己的来源页）。
    /// 带入后「高级选项」保持折叠：折叠行摘要会列出「来源页」，用户仍看得到发出去的内容。
    fn sync_referrer(
        &mut self,
        command_referrer: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hint = if command_referrer.is_empty() {
            captured_referrer(&self.entries, &self.captures)
        } else {
            command_referrer
        };
        if hint == self.referrer_hint {
            return;
        }
        let hint = hint.to_owned();
        let current = self.referrer.read(cx).value().to_string();
        match plan_field_fill(&current, self.referrer_filled.as_deref(), &hint) {
            FieldFill::Keep => {}
            FieldFill::Forget => self.referrer_filled = None,
            FieldFill::Set(value) => {
                self.referrer
                    .update(cx, |input, cx| input.set_value(value.clone(), window, cx));
                self.referrer_filled = Some(value);
            }
            FieldFill::Clear => {
                self.referrer
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.referrer_filled = None;
            }
        }
        self.referrer_hint = hint;
    }

    /// 单条链接且是带 `Authorization` 的浏览器捕获：沿用浏览器认证，不回填站点凭据。
    fn uses_browser_auth(&self) -> bool {
        matches!(self.entries.as_slice(), [entry]
            if self.capture_for(&entry.url).is_some_and(PendingCaptureDto::has_authorization))
    }

    /// 站点凭据回填目标：单条 http(s) 链接，且不沿用浏览器认证。
    fn site_auth_target(&self) -> Option<&str> {
        if self.inferred_capture_target.is_some()
            || (self.target != DispatchTarget::Local
                && self.entries.iter().any(|entry| {
                    self.capture_for(&entry.url).is_some_and(|capture| {
                        capture.suggested_target.is_some() || capture.routing_error.is_some()
                    })
                }))
        {
            return None;
        }
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        (is_http_link(&entry.url) && !self.uses_browser_auth()).then_some(entry.url.as_str())
    }

    /// 链接变化后按站点键查已保存凭据并回填 / 更新 / 清空认证两框（用户手动编辑过则不动）。
    /// 查询去抖；结果回来时目标已变则丢弃。
    fn sync_site_auth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.site_auth_target();
        if target == self.auth_autofill.target.as_deref() {
            return;
        }
        let target = target.map(str::to_owned);
        self.auth_autofill.target.clone_from(&target);
        self.auth_autofill.has_saved_credential = None;
        let Some(url) = target else {
            self.clear_autofilled_auth(window, cx);
            return;
        };
        let port = self.port.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(SITE_AUTH_LOOKUP_DEBOUNCE)
                .await;
            let current = this
                .read_with(cx, |this, _| {
                    this.auth_autofill.target.as_deref() == Some(url.as_str())
                })
                .unwrap_or(false);
            if !current {
                return;
            }
            let credential = match port
                .execute(DownloadsCommand::SiteAuthMatch { url: url.clone() })
                .await
            {
                Ok(DownloadsResult::Value(value)) => {
                    serde_json::from_value::<Option<SiteAuthCredentialDto>>(value).ok()
                }
                _ => None,
            };

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if this.auth_autofill.target.as_deref() != Some(url.as_str()) {
                    return;
                }
                this.auth_autofill.has_saved_credential = credential.as_ref().map(Option::is_some);
                if !this.auth_autofill.dirty {
                    match credential.flatten() {
                        Some(credential) => {
                            this.http_user.update(cx, |input, cx| {
                                input.set_value(credential.user, window, cx)
                            });
                            this.http_password.update(cx, |input, cx| {
                                input.set_value(credential.pass, window, cx)
                            });
                            this.auth_autofill.filled = true;
                        }
                        None => this.clear_autofilled_auth(window, cx),
                    }
                }
                this.sync_category(window, cx);
                cx.notify();
            }) else {
                // 表单或窗口已释放，不再回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn clear_autofilled_auth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.auth_autofill.filled {
            return;
        }
        for input in [&self.http_user, &self.http_password] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.auth_autofill.filled = false;
        cx.notify();
    }

    /// 取走仍未确认的外部捕获（宿主在视图释放时忽略它们，agent 不留悬挂事务）。已随下发或
    /// 云端离线下载处理的捕获已从表单摘出，不在其中。
    pub fn take_captures(&mut self) -> Vec<PendingCaptureDto> {
        self.captures.append(&mut self.discarded_captures);
        std::mem::take(&mut self.captures)
    }

    fn is_batch(&self) -> bool {
        self.entries.len() > 1
    }

    fn all_magnet(&self) -> bool {
        !self.entries.is_empty()
            && self.entries.iter().all(|entry| {
                entry
                    .url
                    .get(..7)
                    .is_some_and(|s| s.eq_ignore_ascii_case("magnet:"))
            })
    }

    /// 当前远端目标；本机为 `None`。
    fn target_entry(&self) -> Option<&DeviceEntry> {
        match &self.target {
            DispatchTarget::Local => None,
            target => self
                .context
                .targets
                .iter()
                .find(|entry| entry.target() == *target),
        }
    }

    /// 不在本机建任务：下发到其他设备，或交给云端离线下载。
    fn is_remote(&self) -> bool {
        self.offline || self.target != DispatchTarget::Local
    }

    /// 离线下载时云端接不了的链接数（ftp、ed2k、thunder 等）。
    fn offline_unsupported_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| !offline_link_supported(&entry.url))
            .count()
    }

    /// 远端保存目录输入按目标路径风格的校验。
    fn remote_dir_check(&self, entry: &DeviceEntry, cx: &App) -> RemoteDirCheck {
        check_remote_save_dir(&self.remote_save_dir.read(cx).value(), entry.path_style)
    }

    fn can_submit(&self, cx: &App) -> bool {
        if self.picking
            || self.checking_subfolder
            || self.preview_gate.is_active()
            || self.manifest.is_some()
            || (self.recording_url.is_none() && self.entries.is_empty())
            || self.ranges.limit_exceeded
            || self.capture_target_block().is_some()
        {
            return false;
        }
        if let Some(input) = &self.recording_url {
            return !self.is_remote()
                && !self.save_dir.read(cx).value().trim().is_empty()
                && self.checksum.read(cx).value().trim().is_empty()
                && recording::valid_url(input.read(cx).value().trim())
                && !self.recording_header_conflict(cx);
        }
        if self.offline {
            return self.offline_available() && self.offline_unsupported_count() == 0;
        }
        if !self.routed_advanced_options(cx).is_empty() {
            return false;
        }
        if self.target == DispatchTarget::Local {
            !self.save_dir.read(cx).value().trim().is_empty()
        } else {
            self.target_entry()
                .is_some_and(|entry| self.remote_dir_check(entry, cx) != RemoteDirCheck::Invalid)
        }
    }

    fn has_routed_capture(&self) -> bool {
        self.entries.iter().any(|entry| {
            self.capture_for(&entry.url).is_some_and(|capture| {
                capture.suggested_target.is_some() || capture.routing_error.is_some()
            })
        })
    }

    fn capture_target_block(&self) -> Option<&'static str> {
        if let Some(error) =
            capture_delegation_block(self.offline, &self.target, &self.entries, &self.captures)
        {
            return Some(error);
        }
        // Cloud Offline is explicitly selected and does not use the inferred device target.
        if self.offline {
            return None;
        }
        if self.target != DispatchTarget::Local
            && self.target_entry().is_none()
            && self.has_routed_capture()
        {
            return Some("captureRoutingTargetUnavailable");
        }
        if let Some((inferred, _)) = &self.inferred_capture_target {
            let raw = inferred.to_pref();
            if self.entries.iter().any(|entry| {
                self.capture_for(&entry.url)
                    .and_then(|capture| capture.suggested_target.as_deref())
                    != Some(raw.as_str())
            }) {
                return Some("captureRoutingMixedDraft");
            }
        }
        None
    }

    fn routed_advanced_options(&self, cx: &App) -> Vec<&str> {
        if self.offline || self.target == DispatchTarget::Local || !self.has_routed_capture() {
            return Vec::new();
        }
        let strings = &self.strings;
        [
            (
                strings.cookie.as_ref(),
                !self.cookie.read(cx).value().trim().is_empty(),
            ),
            (
                strings.referrer.as_ref(),
                !self.referrer.read(cx).value().trim().is_empty(),
            ),
            (
                strings.user_agent.as_ref(),
                !self.user_agent.read(cx).value().trim().is_empty(),
            ),
            (
                strings.http_auth.as_ref(),
                !self.http_user.read(cx).value().is_empty()
                    || !self.http_password.read(cx).value().is_empty(),
            ),
            (strings.http_auth_save.as_ref(), self.save_site_auth),
            (
                strings.headers.as_ref(),
                self.headers
                    .iter()
                    .any(|row| !row.key.read(cx).value().trim().is_empty()),
            ),
            (
                strings.proxy.as_ref(),
                self.proxy_choice != ProxyChoice::FollowGlobal,
            ),
            (
                strings.checksum.as_ref(),
                !self.checksum.read(cx).value().trim().is_empty()
                    || self.entries.iter().any(|entry| !entry.checksum.is_empty()),
            ),
            (strings.ignore_tls.as_ref(), self.ignore_tls_errors),
        ]
        .into_iter()
        .filter_map(|(label, active)| active.then_some(label))
        .collect()
    }

    pub fn set_capture_groups_remaining(&mut self, count: usize, cx: &mut Context<Self>) {
        if count != self.capture_groups_remaining {
            self.capture_groups_remaining = count;
            cx.notify();
        }
    }

    fn target_label(&self, entry: &DeviceEntry) -> SharedString {
        let status = match entry.online {
            Some(true) => &self.strings.device_online,
            Some(false) => &self.strings.device_offline,
            None => &self.strings.device_presence_unknown,
        };
        if entry.is_standalone_link() {
            SharedString::from(format!(
                "{} · {} · {status}",
                entry.label, self.strings.device_lan_tag
            ))
        } else {
            SharedString::from(format!("{} · {status}", entry.label))
        }
    }

    /// 切换「下载到」目标：远端保存目录占位随目标默认目录刷新。
    fn set_target(&mut self, target: DispatchTarget, window: &mut Window, cx: &mut Context<Self>) {
        if target != DispatchTarget::Local
            && !self
                .context
                .targets
                .iter()
                .any(|entry| entry.target() == target)
        {
            return;
        }
        self.target_edited = true;
        self.inferred_capture_target = None;
        self.target = target;
        self.refresh_remote_placeholder(window, cx);
        self.sync_site_auth(window, cx);
        self.sync_probe(window, cx);
        cx.notify();
    }

    /// 切换下载方式：云端离线下载，或回到「下载到」当前设备直接下载（设备选择保留）。
    fn set_offline(&mut self, offline: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.offline == offline || (offline && !self.offline_available()) {
            return;
        }
        self.offline = offline;
        self.save_dir_menu_open = false;
        // 离线下载不在本机探测链接；切回直连时按当前链接重新探测。
        self.sync_probe(window, cx);
        self.sync_duplicate_hint(window, cx);
        cx.notify();
    }

    fn refresh_remote_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = self.strings.remote_dir_placeholder(
            self.target_entry()
                .and_then(|entry| entry.default_save_dir.as_deref()),
        );
        self.remote_save_dir.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
    }

    /// 宿主推送最新的设备名册（在线状态 / 默认目录 / 增减设备）。当前目标已消失则回退本机。
    pub fn set_targets(
        &mut self,
        targets: Vec<DeviceEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context.targets == targets {
            return;
        }
        let was_remote = self.is_remote();
        self.context.targets = targets;
        if let Some((inferred, _)) = &self.inferred_capture_target {
            self.target = resolve_target(inferred.clone(), &self.context.targets)
                .unwrap_or_else(|| inferred.clone());
        } else if self.target != DispatchTarget::Local
            && self.target_entry().is_none()
            && !self.has_routed_capture()
        {
            self.target = DispatchTarget::Local;
        }
        if was_remote != self.is_remote() {
            self.sync_site_auth(window, cx);
            self.sync_probe(window, cx);
        }
        self.refresh_remote_placeholder(window, cx);
        cx.notify();
    }

    /// 宿主拿到 daemon 数据后重投影的环境（冷启动由浏览器扩展唤起时，首个快照尚不带 daemon
    /// 配置 / 队列 / 运行时目录，表单按空环境打开）：队列、手动代理等候选整体替换；保存目录与
    /// 线程数只替换仍停在旧初值的（用户已改、捕获已指定的保持不动）。「下载到」名册与目标
    /// 由 [`Self::set_targets`] 维护，这里不动。
    pub fn refresh_context(
        &mut self,
        context: NewDownloadContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let NewDownloadContext {
            save_dir,
            save_dir_history,
            category_save_dir_history,
            queue_id,
            segments,
            queues,
            global_user_agent,
            category_route,
            category_options,
            user_agent_presets,
            custom_categories,
            manual_proxy_url,
            initial_category_mode,
            ..
        } = context;
        let current = self.save_dir.read(cx).value().to_string();
        let save_dir_was_untouched = current == self.context.save_dir
            && save_dir_untouched(
                &current,
                &self.context.save_dir,
                self.category_written_dir.as_deref(),
                self.category_dir_manually_edited,
            );
        if save_dir != self.context.save_dir && save_dir_was_untouched {
            let value = save_dir.clone();
            self.save_dir
                .update(cx, |input, cx| input.set_value(value, window, cx));
            if self.category_written_dir.is_some() {
                self.category_written_dir = Some(save_dir.trim().to_owned());
            }
        }
        let previous_segments = self.context.segments;
        if segments != previous_segments
            && self.threads == ThreadChoice::from_segments(previous_segments)
            && *self.custom_threads.read(cx).value() == *custom_threads_text(previous_segments)
        {
            self.threads = ThreadChoice::from_segments(segments);
            self.custom_threads.update(cx, |input, cx| {
                input.set_value(custom_threads_text(segments), window, cx)
            });
        }
        if manual_proxy_url.is_empty() && self.proxy_choice == ProxyChoice::GlobalManual {
            self.proxy_choice = ProxyChoice::FollowGlobal;
        }
        self.context.save_dir = save_dir;
        self.context.save_dir_history = save_dir_history;
        self.context.category_save_dir_history = category_save_dir_history;
        self.context.queue_id = queue_id;
        self.context.segments = segments;
        self.context.queues = queues;
        self.context.category_route = category_route;
        self.context.category_options = category_options;
        self.context.user_agent_presets = user_agent_presets;
        if self.ua_preset != UA_PRESET_CUSTOM {
            let value = self.user_agent.read(cx).value();
            self.ua_preset = self
                .context
                .user_agent_presets
                .iter()
                .position(|preset| preset.value == value.as_ref())
                .map_or_else(
                    || detect_ua_preset(&value).to_owned(),
                    |index| format!("saved:{index}"),
                );
        }
        self.context.custom_categories = custom_categories;
        self.context.initial_category_mode = initial_category_mode;
        if !self.category_mode_touched && save_dir_was_untouched {
            let mode = restore_category_mode(
                self.context.initial_category_mode.as_deref(),
                &self.context.category_options,
            );
            self.set_category_mode(mode, window, cx);
            self.category_mode_touched = false;
        } else if let CategoryMode::Category(id) = &self.category_mode
            && !self
                .context
                .category_options
                .iter()
                .any(|option| option.id == *id)
        {
            self.category_mode = CategoryMode::Auto;
        }
        self.context.manual_proxy_url = manual_proxy_url;
        if !self.update_probe_user_agent(&global_user_agent, window, cx) {
            self.sync_category(window, cx);
        }
        cx.notify();
    }

    /// An open form uses current queue defaults when deciding if a link probe
    /// observed the same request as the one about to be submitted.
    pub fn refresh_probe_settings(
        &mut self,
        snapshot: &AgentSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queues = &snapshot.daemon.queues;
        let queues_changed = self.context.queues.len() != queues.len()
            || self
                .context
                .queues
                .iter()
                .zip(queues)
                .any(|(current, queue)| {
                    current.id != queue.queue_id
                        || current.name != queue.name
                        || current.default_user_agent != queue.default_user_agent
                });
        if queues_changed {
            self.context.queues = queues.iter().map(NewDownloadQueue::from).collect();
        }
        let user_agent = snapshot
            .daemon
            .config
            .values
            .get("global_user_agent")
            .map_or("", String::as_str);
        let user_agent_changed = self.update_probe_user_agent(user_agent, window, cx);
        if queues_changed && !user_agent_changed {
            self.sync_preflight(window, cx);
        }
        if user_agent_changed || queues_changed {
            cx.notify();
        }
    }

    fn update_probe_user_agent(
        &mut self,
        user_agent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.context.global_user_agent == user_agent {
            return false;
        }
        user_agent.clone_into(&mut self.context.global_user_agent);
        self.probe.invalidate();
        self.sync_probe(window, cx);
        true
    }

    /// 把一次本机提交的保存目录记入历史（偏好关闭时不记）；目录是用户手动选的且表单当前
    /// 对应某个分类时，另记入该分类的目录记忆。尽力而为，失败只做诊断记录。
    fn record_save_dir_history(&mut self, dir: &str, cx: &mut Context<Self>) {
        if let Some(history) = self.context.save_dir_history.as_mut()
            && let Some(next) = record_save_dir(history, dir)
        {
            let value = serde_json::Value::from(next.clone());
            *history = next;
            self.write_local_preference(SAVE_DIR_HISTORY_PREF, value, cx);
        }
        if self.save_dir_untouched(cx) {
            return;
        }
        let Some(category) = self.memory_category().map(str::to_owned) else {
            return;
        };
        let Some(history) = self.context.category_save_dir_history.as_mut() else {
            return;
        };
        let Some(next) = record_category_save_dir(history, &category, dir) else {
            return;
        };
        let value = match serde_json::to_value(&next) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("category save dir history encode failed: {error}");
                return;
            }
        };
        *history = next;
        self.write_local_preference(CATEGORY_SAVE_DIR_HISTORY_PREF, value, cx);
    }

    /// 设备本地偏好写入：尽力而为，失败只做诊断记录。
    fn write_local_preference(
        &self,
        key: &'static str,
        value: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let write = self
            .port
            .execute(DownloadsCommand::SetLocalPreference { key, value });
        // 表单随后可能关窗：写入在后台执行器上跑完，不随视图释放而取消。
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = write.await {
                    eprintln!(
                        "local preference write failed: {:?} ({:?})",
                        error.code, error.reason
                    );
                }
            })
            .detach();
    }

    fn segments(&self, cx: &App) -> i32 {
        match self.threads {
            ThreadChoice::Auto => 0,
            ThreadChoice::Preset(value) => value.min(MAX_THREADS),
            ThreadChoice::Custom => custom_segments(&self.custom_threads.read(cx).value()),
        }
    }

    fn header_map(&self, cx: &App) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for row in &self.headers {
            let key = row.key.read(cx).value().trim().to_owned();
            if key.is_empty() {
                continue;
            }
            map.insert(key, row.value.read(cx).value().trim().to_owned());
        }
        map
    }

    /// 草稿 → 请求选项。
    fn draft_options(&self, later: bool, queue_override: Option<String>, cx: &App) -> DraftOptions {
        let queue_id = queue_override.unwrap_or_else(|| {
            if later {
                fluxdown_protocol::LATER_QUEUE_ID.to_owned()
            } else {
                self.context.queue_id.clone()
            }
        });
        DraftOptions {
            save_dir: self.save_dir.read(cx).value().trim().to_owned(),
            segments: self.segments(cx),
            cookies: self.cookie.read(cx).value().trim().to_owned(),
            referrer: self.referrer.read(cx).value().trim().to_owned(),
            proxy_url: self.proxy_choice.wire(
                &self.context.manual_proxy_url,
                &self.custom_proxy.read(cx).value(),
            ),
            user_agent: self.user_agent.read(cx).value().trim().to_owned(),
            queue_id,
            checksum: checksum_spec(self.hash_algorithm, &self.checksum.read(cx).value()),
            ignore_tls_errors: self.ignore_tls_errors,
            headers: self.header_map(cx),
            start_paused: later,
            rename: self.manual_rename(cx),
            http_user: self.http_user.read(cx).value().trim().to_owned(),
            http_password: self.http_password.read(cx).value().to_string(),
            save_site_auth: self.save_site_auth,
        }
    }

    fn submit(
        &mut self,
        later: bool,
        queue_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_submit(cx) {
            return;
        }
        if self.recording_url.is_some() {
            self.submit_recording(later, queue_override, window, cx);
            return;
        }
        // 云端离线与远端目标都没有队列 / 稍后下载：只有立即开始一条路径。
        if self.offline {
            if !later && queue_override.is_none() {
                self.submit_offline(window, cx);
            }
            return;
        }
        if let Some(entry) = self.target_entry().cloned() {
            if !later && queue_override.is_none() {
                self.submit_remote(&entry, window, cx);
            }
            return;
        }
        let options = self.draft_options(later, queue_override, cx);
        let mut built = build_requests(&self.entries, &options);
        if options.rename.is_empty() && !self.capture_names.is_empty() {
            for item in &mut built.items {
                if let Some(capture) = self.capture_for(&item.request.url)
                    && let Some(name) = self.capture_names.get(&capture.transaction_id)
                {
                    item.capture_name = Some(CaptureNameChoice {
                        transaction_id: capture.transaction_id.clone(),
                        name: name.clone(),
                    });
                }
            }
        }
        let subfolder = self
            .use_subfolder
            .then(|| self.subfolder_target(cx))
            .flatten()
            .map(|path| SubfolderDestination {
                path,
                category_mode: self.category_mode.clone(),
            });
        if built.items.len() == 1 {
            let item = &mut built.items[0];
            item.request.name_hint = self
                .ordinary_name_hint(
                    &item.request.url,
                    &item.request.file_name,
                    &options.queue_id,
                    cx,
                )
                .map(str::to_owned);
            let capture = self.capture_for(&item.request.url);
            let request = self.preview_task_request(&built, capture, cx);
            if crate::model::preview::previewable(&request) {
                self.start_preview(built, request, subfolder, window, cx);
                return;
            }
        }
        self.submit_requests(built, CaptureLookup::ByUrl, subfolder, window, cx);
    }

    fn preview_task_request(
        &self,
        built: &BuiltRequests,
        capture: Option<&PendingCaptureDto>,
        cx: &App,
    ) -> fluxdown_protocol::CreateTaskRequest {
        let item = &built.items[0];
        let Some(capture) = capture else {
            return built.request_for(item);
        };
        let mut request_item = item.request.clone();
        if let Some(choice) = &item.capture_name {
            request_item.file_name = choice.name.to_string();
        }
        capture_task_request(
            &built.common,
            request_item,
            capture,
            &self.context.save_dir,
            self.context.category_route.as_ref(),
            self.routes_by_category(cx),
        )
        .0
    }

    fn submit_requests(
        &mut self,
        built: BuiltRequests,
        capture_lookup: CaptureLookup,
        subfolder: Option<SubfolderDestination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(subfolder) = subfolder else {
            self.dispatch_requests(built, capture_lookup, None, window, cx);
            return;
        };
        self.checking_subfolder = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let path = std::path::PathBuf::from(&subfolder.path);
            let result = cx
                .background_executor()
                .spawn(async move { check_subfolder(&path) })
                .await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.finish_subfolder_check(built, capture_lookup, subfolder, result, window, cx);
            }) else {
                // The window was closed during the filesystem check.
                return;
            };
        })
        .detach();
    }

    fn finish_subfolder_check(
        &mut self,
        mut built: BuiltRequests,
        capture_lookup: CaptureLookup,
        subfolder: SubfolderDestination,
        result: Result<(), SubfolderError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.checking_subfolder = false;
        cx.notify();
        let same_item = match (self.entries.as_slice(), built.items.as_slice()) {
            ([entry], [item]) => {
                let rename = self.rename_value(cx);
                let (name, explicit) = entry.effective_name(&rename);
                let (submitted_name, submitted_explicit) = item.capture_name.as_ref().map_or(
                    (item.request.file_name.as_str(), item.file_name_explicit),
                    |choice| (choice.name.as_str(), true),
                );
                entry.url == item.request.url
                    && submitted_name == name
                    && submitted_explicit == explicit
            }
            _ => false,
        };
        if !self.can_submit(cx)
            || !same_item
            || !self.use_subfolder
            || self.is_remote()
            || !self.save_dir_untouched(cx)
            || self.category_mode != subfolder.category_mode
        {
            let message = self
                .translator
                .read(cx)
                .text("downloadSubfolderFormChanged");
            window.push_notification(toast::warning(message.to_owned()), cx);
            return;
        }
        if let Err(error) = result {
            let translator = self.translator.read(cx);
            let message = match error {
                SubfolderError::Occupied => translator.text("downloadSubfolderOccupied").to_owned(),
                SubfolderError::BrokenLink => {
                    translator.text("downloadSubfolderBrokenLink").to_owned()
                }
                SubfolderError::Io(error) => translator.text_with(
                    "downloadSubfolderUnavailable",
                    &[("error", &error.to_string())],
                ),
            };
            window.push_notification(toast::error(SharedString::from(message)), cx);
            return;
        }
        // Dispatch the exact destination the user chose and the filesystem checked.
        // A background name probe can change the form's prediction in the meantime.
        let base = std::mem::replace(&mut built.common.save_dir, subfolder.path);
        self.dispatch_requests(built, capture_lookup, Some(base), window, cx);
    }

    fn dispatch_requests(
        &mut self,
        built: BuiltRequests,
        capture_lookup: CaptureLookup,
        subfolder_base: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let CaptureLookup::Preview(Some(id)) = &capture_lookup
            && !self
                .captures
                .iter()
                .any(|capture| &capture.transaction_id == id)
        {
            return;
        }
        let BuiltRequests { common, items } = built;
        let follows_category = subfolder_base.is_none() && self.routes_by_category(cx);
        let mut tasks = Vec::with_capacity(items.len());
        let mut captures = Vec::new();
        let single = items.len() == 1;
        for item in items {
            let mut file_name_explicit = item.file_name_explicit;
            let choice = item.capture_name;
            let mut item = item.request;
            // Preview and the subfolder check can outlive the settings used by the probe.
            if item.name_hint.is_some()
                && item.name_hint.as_deref()
                    != self.ordinary_name_hint(&item.url, &item.file_name, &common.queue_id, cx)
            {
                item.name_hint = None;
            }
            match self
                .captures
                .iter()
                .position(|capture| match &capture_lookup {
                    CaptureLookup::ByUrl => capture.url == item.url,
                    CaptureLookup::Preview(id) => id.as_ref() == Some(&capture.transaction_id),
                }) {
                Some(index) => {
                    let capture = self.captures.remove(index);
                    if let Some(choice) =
                        choice.filter(|choice| choice.transaction_id == capture.transaction_id)
                    {
                        item.file_name = choice.name.to_string();
                        file_name_explicit = true;
                    }
                    // The confirmed capture supplies its own browser filename hint.
                    if single && !file_name_explicit {
                        item.file_name.clear();
                    }
                    let (request, disable_intake_category_route) = capture_task_request(
                        &common,
                        item,
                        &capture,
                        &self.context.save_dir,
                        self.context.category_route.as_ref(),
                        follows_category,
                    );
                    captures.push(CapturedTask {
                        transaction_id: capture.transaction_id,
                        file_name_explicit,
                        request,
                        disable_intake_category_route,
                    });
                }
                None => tasks.push(item),
            }
        }
        self.record_save_dir_history(subfolder_base.as_deref().unwrap_or(&common.save_dir), cx);
        let offered_save_dir = self.context.save_dir.clone();
        (self.on_submit)(
            NewDownloadSubmission::Tasks {
                common: Box::new(common),
                items: tasks,
                captures,
                // A derived subfolder is the final directory, not a new category route root.
                category_route: self
                    .context
                    .category_route
                    .clone()
                    .filter(|_| follows_category),
                subfolder_base,
                last_category_mode: category_mode_preference(&self.category_mode),
                offered_save_dir,
            },
            window,
            cx,
        );
        window.remove_window();
    }

    fn pick_torrent_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking || self.ranges.limit_exceeded {
            return;
        }
        self.picking = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(self.strings.select_torrent.clone()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths
                    .into_iter()
                    .filter(|path| has_extension(path, &["torrent"]))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.picking = false;
                cx.notify();
                if paths.is_empty() || this.ranges.limit_exceeded {
                    return;
                }
                let options = TorrentFileOptions {
                    save_dir: this.save_dir.read(cx).value().trim().to_owned(),
                    queue_id: this.context.queue_id.clone(),
                    start_paused: false,
                };
                (this.on_submit)(
                    NewDownloadSubmission::TorrentFiles {
                        paths,
                        options,
                        last_category_mode: category_mode_preference(&this.category_mode),
                    },
                    window,
                    cx,
                );
                // 只提交了种子：表单里尚未提交的链接留给用户继续处理，没有待处理链接才关窗。
                if this.entries.is_empty() {
                    window.remove_window();
                }
            }) else {
                // 表单或窗口已释放，不再回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn import_txt_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking {
            return;
        }
        self.picking = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(self.strings.import_txt.clone()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths
                    .into_iter()
                    .filter(|path| has_extension(path, &["txt", "text"]))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let cancelled = paths.is_empty();
            // 读文件在后台线程：单文件读取失败跳过，继续处理其他文件。
            let imported = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .iter()
                        .filter_map(|path| std::fs::read_to_string(path).ok())
                        .flat_map(|content| parse_entries(&content, true))
                        .collect::<Vec<_>>()
                })
                .await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.picking = false;
                cx.notify();
                if cancelled {
                    return;
                }
                if imported.is_empty() {
                    window.push_notification(
                        toast::warning(this.strings.import_txt_none.clone()),
                        cx,
                    );
                    return;
                }
                let count = imported.len();
                let merged = append_entries(
                    &this.urls.read(cx).value(),
                    imported,
                    &mut this.literal_urls,
                );
                this.urls
                    .update(cx, |input, cx| input.set_value(merged, window, cx));
                this.refresh_entries(window, cx);
                window
                    .push_notification(toast::success(this.strings.format_import_found(count)), cx);
            }) else {
                // 表单或窗口已释放，不再回写异步结果。
                return;
            };
        })
        .detach();
    }

    /// 下发到其他设备：每条链接一次下发，目录空 = 目标设备默认目录；已随下发处理的外部
    /// 捕获从表单摘出（宿主忽略 agent 里对应的待确认事务）。
    fn submit_remote(&mut self, entry: &DeviceEntry, window: &mut Window, cx: &mut Context<Self>) {
        let save_dir = match self.remote_dir_check(entry, cx) {
            RemoteDirCheck::Invalid => return,
            RemoteDirCheck::UseDefault => None,
            RemoteDirCheck::Explicit(dir) => Some(dir),
        };
        let (items, captures) = build_remote_items(
            &self.entries,
            &self.manual_rename(cx),
            &mut self.captures,
            &self.capture_names,
            self.inferred_capture_target.is_some(),
            || entry.target().to_pref(),
        );
        // 捕获指定精确线路；普通、未绑定捕获的表单优先采用设备的在线直连。
        let route = items
            .iter()
            .find_map(|item| {
                let (_, target) = item.capture_route.as_ref()?;
                DispatchTarget::from_pref(target)
            })
            .unwrap_or_else(|| entry.route());
        let target_offline =
            matches!(route, DispatchTarget::Cloud(_)) && entry.online == Some(false);
        (self.on_submit)(
            NewDownloadSubmission::Remote(RemoteSubmission {
                target: route,
                remember_target: self
                    .inferred_capture_target
                    .is_none()
                    .then(|| entry.target()),
                device_label: entry.label.clone(),
                target_offline,
                items,
                save_dir,
                captures,
            }),
            window,
            cx,
        );
        window.remove_window();
    }

    /// 交给云端离线下载。http(s) 条目带上表单的取源请求上下文，并把各自的外部捕获事务从表单
    /// 摘出配对（`capture_id`，由离线下载结束事务，窗口释放时不再被忽略）；其余条目的捕获留在
    /// 表单里，随释放一并忽略。
    fn submit_offline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(on_offline_submit) = self.on_offline_submit.clone() else {
            return;
        };
        let draft = self.offline_draft(cx);
        let mut items = build_offline_items(&self.entries, &mut self.captures, &draft);
        if draft.rename.is_empty() {
            for item in &mut items {
                if let Some(name) = item
                    .capture_id
                    .as_ref()
                    .and_then(|id| self.capture_names.get(id))
                {
                    item.file_name = Some(name.to_string());
                }
            }
        }
        on_offline_submit(items, window, cx);
        window.remove_window();
    }

    /// 离线下载只取高级选项里对云端取源有意义的部分（UA / 来源页 / Cookie / 请求头 / HTTP 认证）。
    fn offline_draft(&self, cx: &App) -> OfflineDraft {
        OfflineDraft {
            user_agent: self.user_agent.read(cx).value().trim().to_owned(),
            referrer: self.referrer.read(cx).value().trim().to_owned(),
            cookies: self.cookie.read(cx).value().trim().to_owned(),
            headers: self.header_map(cx).into_iter().collect(),
            http_user: self.http_user.read(cx).value().trim().to_owned(),
            http_password: self.http_password.read(cx).value().to_string(),
            rename: self.manual_rename(cx),
        }
    }

    fn pick_save_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 系统目录选择器只能选本机目录；远端目录靠输入。
        if self.picking || self.is_remote() {
            return;
        }
        self.save_dir_menu_open = false;
        self.picking = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.strings.save_dir_placeholder.clone()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = match receiver.await {
                Ok(Ok(Some(paths))) => paths.first().map(|path| path.display().to_string()),
                _ => None,
            };

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.picking = false;
                if let Some(path) = picked {
                    this.category_dir_manually_edited = true;
                    this.use_subfolder = false;
                    this.save_dir
                        .update(cx, |input, cx| input.set_value(path, window, cx));
                    this.sync_preflight(window, cx);
                }
                cx.notify();
            }) else {
                // 表单或窗口已释放，不再回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn add_header_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_header_row("", "", window, cx);
        cx.notify();
    }

    fn push_header_row(
        &mut self,
        name: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.header_seq += 1;
        let key_hint = self.strings.header_name.clone();
        let value_hint = self.strings.header_value.clone();
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(key_hint)
                .default_value(name.to_owned())
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(value_hint)
                .default_value(value.to_owned())
        });
        cx.subscribe_in(&key, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::Change = event {
                this.sync_category(window, cx);
                if this.is_recording_form() {
                    cx.notify();
                }
            }
        })
        .detach();
        self.headers.push(HeaderRow {
            id: self.header_seq,
            key,
            value,
        });
        self.header_seq
    }

    fn set_threads(&mut self, choice: ThreadChoice, window: &mut Window, cx: &mut Context<Self>) {
        if choice == ThreadChoice::Custom && self.threads != ThreadChoice::Custom {
            // 进入自定义：若当前是数字预设则预填，便于快速编辑。
            let prefill = match self.threads {
                ThreadChoice::Preset(value) => value.to_string(),
                _ => String::new(),
            };
            self.custom_threads.update(cx, |input, cx| {
                input.set_value(prefill, window, cx);
                input.focus(window, cx);
            });
        }
        self.threads = choice;
        cx.notify();
    }

    fn set_ua_preset(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.ua_preset.clone_from(&key);
        let value = if key == UA_PRESET_CUSTOM {
            None
        } else if let Some(index) = key
            .strip_prefix("saved:")
            .and_then(|part| part.parse::<usize>().ok())
        {
            self.context
                .user_agent_presets
                .get(index)
                .map(|preset| preset.value.clone())
        } else {
            Some(ua_preset_value(&key).to_owned())
        };
        if let Some(value) = value {
            self.user_agent
                .update(cx, |input, cx| input.set_value(value, window, cx));
            self.sync_category(window, cx);
        }
        cx.notify();
    }

    fn queue_label(&self, queue_id: &str) -> SharedString {
        self.context
            .queues
            .iter()
            .find(|queue| queue.id == queue_id)
            .map_or_else(
                || self.strings.queue_name(queue_id, queue_id),
                |queue| self.strings.queue_name(&queue.id, &queue.name),
            )
    }

    fn proxy_label(&self, choice: ProxyChoice) -> SharedString {
        match choice {
            ProxyChoice::FollowGlobal => self.strings.proxy_follow.clone(),
            ProxyChoice::Direct => self.strings.proxy_direct.clone(),
            ProxyChoice::System => self.strings.proxy_system.clone(),
            ProxyChoice::GlobalManual => self.strings.proxy_global_manual.clone(),
            ProxyChoice::Custom => self.strings.proxy_custom.clone(),
        }
    }

    fn ua_label(&self, key: &str) -> SharedString {
        if let Some(index) = key
            .strip_prefix("saved:")
            .and_then(|part| part.parse::<usize>().ok())
        {
            return self.context.user_agent_presets.get(index).map_or_else(
                || self.strings.ua_custom.clone(),
                |preset| preset.name.clone().into(),
            );
        }
        match key {
            "chrome" => self.strings.ua_chrome.clone(),
            "firefox" => self.strings.ua_firefox.clone(),
            "edge" => self.strings.ua_edge.clone(),
            "safari" => self.strings.ua_safari.clone(),
            UA_PRESET_CUSTOM => self.strings.ua_custom.clone(),
            _ => self.strings.ua_inherit.clone(),
        }
    }

    fn threads_label(&self, choice: ThreadChoice) -> SharedString {
        match choice {
            ThreadChoice::Auto => self.strings.threads_auto.clone(),
            ThreadChoice::Preset(value) => SharedString::from(value.to_string()),
            ThreadChoice::Custom => self.strings.threads_custom.clone(),
        }
    }

    /// 单选下拉：当前项打勾，禁用项置灰；选择后经弱引用回写表单。
    /// `width = None` 时铺满所在字段宽度（与输入框同高同宽）。
    fn dropdown<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        width: Option<Pixels>,
        current: T,
        options: Vec<(T, SharedString, bool)>,
        on_pick: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = options
            .iter()
            .find(|(value, _, _)| *value == current)
            .map(|(_, label, _)| label.clone())
            .unwrap_or_default();
        let button = Button::new(id)
            .outline()
            .control(cx)
            .label(label)
            .dropdown_caret(true)
            .map(|button| match width {
                Some(width) => button.flex_none().w(width),
                None => button.w_full(),
            });
        Self::pick_menu(button, current, options, on_pick, cx)
    }

    /// 给触发按钮挂单选菜单：当前项打勾，禁用项置灰；选择后经弱引用回写表单。
    fn pick_menu<T: Clone + PartialEq + 'static>(
        button: Button,
        current: T,
        options: Vec<(T, SharedString, bool)>,
        on_pick: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        let on_pick = Rc::new(on_pick);
        button
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                options.iter().fold(menu, |menu, (value, label, disabled)| {
                    let checked = *value == current;
                    let this = this.clone();
                    let value = value.clone();
                    let on_pick = on_pick.clone();
                    menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(checked)
                            .disabled(*disabled)
                            .on_click(move |_, window, cx| {
                                let value = value.clone();

                                let Ok(()) = this.update(cx, |this, cx| {
                                    on_pick(this, value, window, cx);
                                }) else {
                                    // 视图已释放，结束这次回调而不再更新状态。
                                    return;
                                };
                            }),
                    )
                })
            })
            .into_any_element()
    }

    /// 队列选择菜单：选中即以该队列提交（`later` 决定是否暂停）。
    fn queue_menu(
        &self,
        later: bool,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let this = cx.weak_entity();
        let queues = self
            .context
            .queues
            .iter()
            .map(|queue| {
                (
                    queue.id.clone(),
                    self.strings.queue_name(&queue.id, &queue.name),
                )
            })
            .collect::<Vec<_>>();
        move |menu, _, _| {
            queues.iter().fold(menu, |menu, (queue_id, label)| {
                let this = this.clone();
                let queue_id = queue_id.clone();
                menu.item(
                    PopupMenuItem::new(label.clone()).on_click(move |_, window, cx| {
                        let queue_id = queue_id.clone();

                        let Ok(()) = this.update(cx, |this, cx| {
                            this.submit(later, Some(queue_id), window, cx);
                        }) else {
                            // 视图已释放，结束这次回调而不再更新状态。
                            return;
                        };
                    }),
                )
            })
        }
    }

    /// 多行输入（链接 / Cookie）：13px 正文，与单行输入框同一视觉体系。
    ///
    /// 不要再加 `px`/`py`：多行 `Input` 已按尺寸给内部编辑区设置了内边距，外层再叠
    /// 一层会让文字离边框两倍远。
    ///
    /// `height` 为默认字号下的高度；至少容纳 `lines` 行正文加上下小间距，文字放大后随行高增长。
    fn textarea(state: &Entity<TextareaState>, height: Pixels, lines: f32, cx: &App) -> Textarea {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let text_height = tokens.typography.sm.line_height * lines + tokens.spacing.xs * 2.;
        Textarea::new(state)
            .h(height.max(text_height))
            .w_full()
            .text_size(tokens.typography.sm.size)
            .line_height(tokens.typography.sm.line_height)
    }

    /// 开关行（放进 `option_group`）。
    fn toggle(
        &self,
        id: &'static str,
        title: SharedString,
        description: Option<SharedString>,
        checked: bool,
        on_change: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        option_row(
            title,
            description,
            Switch::new(id).checked(checked).on_click(cx.listener(
                move |this, checked: &bool, _, cx| {
                    on_change(this, *checked);
                    cx.notify();
                },
            )),
            cx,
        )
        .into_any_element()
    }

    /// 链接：标签行左侧是批量条数与格式说明（悬停查看），右侧是种子 / 文本导入（批量时另有
    /// 导出）；输入框下方只在需要时出现范围预览、错误、批量重复提示与捕获说明。
    fn render_urls(&self, cx: &mut Context<Self>) -> Div {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let spacing = tokens.spacing;
        let count = self.entries.len();
        let has_text = !self.urls.read(cx).value().trim().is_empty();
        let help = SharedString::from(format!(
            "{}\n{}",
            self.strings.subtitle, self.strings.url_range_hint
        ));
        let title = h_flex()
            .items_center()
            .gap(spacing.xs)
            .child(field_label(self.strings.url_label.clone(), cx))
            .child(
                div()
                    .id("new-download-url-help")
                    .child(
                        Icon::new(FluxIcon::Info)
                            .size(extended.icon.sm)
                            .text_color(extended.colors.text_tertiary),
                    )
                    .tooltip(move |window, cx| tooltip_view(help.clone(), window, cx)),
            )
            .when(count > 1, |title| {
                title.child(
                    div()
                        .px(spacing.xs + spacing.xxs)
                        .rounded_full()
                        .bg(tokens.colors.muted)
                        .text_size(tokens.typography.xs.size)
                        .line_height(tokens.typography.xs.line_height)
                        .text_color(tokens.colors.muted_foreground)
                        .child(self.strings.format_url_count(count)),
                )
            });
        let export_label = self
            .translator
            .read(cx)
            .text("exportTaskInfoTxt")
            .to_owned();
        let actions = h_flex()
            .items_center()
            .gap(spacing.xxs)
            .child(
                Button::new("new-download-open-torrent")
                    .ghost()
                    .icon(FluxIcon::Magnet)
                    .label(self.strings.open_torrent.clone())
                    .control(cx)
                    .disabled(self.picking || self.is_remote() || self.ranges.limit_exceeded)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.pick_torrent_files(window, cx);
                    })),
            )
            .child(
                Button::new("new-download-import-txt")
                    .ghost()
                    .icon(FluxIcon::FileText)
                    .label(self.strings.import_txt.clone())
                    .control(cx)
                    .disabled(self.picking)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.import_txt_files(window, cx);
                    })),
            )
            .when(count > 1, |actions| {
                actions.child(
                    Button::new("new-download-export-info")
                        .ghost()
                        .icon(FluxIcon::FileText)
                        .control_icon(cx)
                        .tooltip(export_label)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let failed = this
                                .translator
                                .read(cx)
                                .text("taskInfoExportFailed")
                                .to_owned();
                            let header = task_info_header(this.translator.read(cx));
                            let text = batch_link_info_text(header, &this.entries);
                            save_task_info(text, failed, window, cx);
                        })),
                )
            });
        v_flex()
            .w_full()
            .gap(spacing.xs + spacing.xxs)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(spacing.sm)
                    .child(title)
                    .child(actions),
            )
            .child(Self::textarea(&self.urls, px(72.), 3., cx))
            .when(self.ranges.limit_exceeded, |this| {
                this.child(field_error(self.strings.url_range_limit.clone(), cx))
            })
            .children(self.ranges.preview.map(|(first, last)| {
                v_flex().w_full().min_w_0().children(
                    std::iter::once(first)
                        .chain((last != first).then_some(last))
                        .enumerate()
                        .filter_map(|(position, index)| {
                            let url = SharedString::from(self.entries.get(index)?.url.clone());
                            Some(
                                field_hint(url.clone(), cx)
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis_middle()
                                    .id(("url-range-preview", position))
                                    .tooltip(move |window, cx| {
                                        tooltip_view(url.clone(), window, cx)
                                    }),
                            )
                        }),
                )
            }))
            .when(
                has_text && count == 0 && !self.ranges.limit_exceeded,
                |this| this.child(field_error(self.strings.no_valid_url.clone(), cx)),
            )
            .when(
                self.offline && count > 0 && self.offline_unsupported_count() > 0,
                |this| this.child(field_error(self.strings.offline_unsupported.clone(), cx)),
            )
            // 单条链接的重复提示在文件卡片里。
            .children(
                (count > 1)
                    .then(|| self.render_duplicate_hint(cx))
                    .flatten(),
            )
            .when(!self.captures.is_empty() && !self.is_remote(), |this| {
                this.child(field_hint(self.strings.capture_context_hint.clone(), cx))
            })
    }

    /// 「下载到」目标选择（页脚左侧）：本机 / 云设备 / 已配对设备；没有其他设备或选了云端离线
    /// 下载时不显示。
    fn render_target_picker(&self, cx: &mut Context<Self>) -> Option<Div> {
        let unavailable = self.target != DispatchTarget::Local
            && self.target_entry().is_none()
            && self.has_routed_capture();
        if self.recording_url.is_some()
            || self.offline
            || (self.context.targets.is_empty() && !unavailable)
        {
            return None;
        }
        let mut options = vec![(
            DispatchTarget::Local,
            self.strings.this_device.clone(),
            false,
        )];
        options.extend(
            self.context
                .targets
                .iter()
                .map(|entry| (entry.target(), self.target_label(entry), false)),
        );
        let (icon, label) = match self.target_entry() {
            None if unavailable => (
                FluxIcon::HardDrive,
                SharedString::from(
                    self.translator
                        .read(cx)
                        .text("captureRoutingDeviceUnavailable")
                        .to_owned(),
                ),
            ),
            None => (FluxIcon::HardDrive, self.strings.this_device.clone()),
            Some(entry) => (
                match entry.kind {
                    DeviceKind::Cloud => FluxIcon::Cloud,
                    DeviceKind::Paired => FluxIcon::Network,
                },
                SharedString::from(entry.label.clone()),
            ),
        };
        let button = Button::new("new-download-target")
            .ghost()
            .icon(icon)
            .label(label)
            .control(cx)
            .dropdown_caret(true)
            .min_w_0()
            .max_w(px(TARGET_PICKER_MAX_WIDTH))
            .tooltip(self.strings.download_to_hint.clone());
        let gap = active_theme(cx).tokens().spacing.xs;
        Some(
            h_flex()
                .min_w_0()
                .items_center()
                .gap(gap)
                .child(field_hint(self.strings.download_to.clone(), cx).flex_none())
                .children(
                    (self.inferred_capture_target.is_some() && !unavailable).then(|| {
                        let label = self
                            .translator
                            .read(cx)
                            .text("captureRoutingByRule")
                            .to_owned();
                        field_hint(label, cx).flex_none()
                    }),
                )
                .child(Self::pick_menu(
                    button,
                    self.target.clone(),
                    options,
                    |this, target, window, cx| this.set_target(target, window, cx),
                    cx,
                )),
        )
    }

    /// 下载方式（迅雷式一步切换）：直接下载 / 云端离线下载；离线不可用时不显示。
    fn render_mode_switch(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.recording_url.is_some() || !self.offline_available() {
            return None;
        }
        let this = cx.weak_entity();
        Some(h_flex().min_w_0().justify_end().child(segmented_tabs(
            "new-download-mode",
            [
                self.strings.direct_download.clone(),
                self.strings.offline_target.clone(),
            ],
            usize::from(self.offline),
            move |index, window, cx| {
                let Ok(()) = this.update(cx, |this, cx| this.set_offline(index == 1, window, cx))
                else {
                    // 视图已释放，结束这次回调而不再更新状态。
                    return;
                };
            },
            cx,
        )))
    }

    /// 远端目标说明：离线 / 在线未知时先提示，再说明只发送链接、文件名与保存目录。
    fn remote_target_hint(&self, entry: &DeviceEntry) -> SharedString {
        let offline = match (entry.online, entry.kind) {
            (Some(true), _) => None,
            (Some(false), DeviceKind::Cloud) => Some(&self.strings.target_offline_hint),
            (Some(false), DeviceKind::Paired) => Some(&self.strings.target_paired_offline_hint),
            (None, _) => Some(&self.strings.device_presence_unknown),
        };
        match offline {
            Some(offline) => {
                SharedString::from(format!("{offline} {}", self.strings.remote_options_hint))
            }
            None => self.strings.remote_options_hint.clone(),
        }
    }

    fn subfolder_target(&self, cx: &App) -> Option<String> {
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        if self.is_remote() || !self.save_dir_untouched(cx) {
            return None;
        }
        let rename = self.rename_value(cx);
        suggested_subfolder(
            &self.save_dir.read(cx).value(),
            &entry.url,
            if rename.is_empty() {
                &entry.file_name
            } else {
                &rename
            },
        )
    }

    /// 保存字段外壳：标签行左侧「保存目录」，离线可用时右侧是「直接下载 / 云端离线下载」
    /// 分段切换（迅雷式一步切换，与「下载链接」标签行右侧的导入按钮同一排布）。
    fn save_field(
        &self,
        control: impl IntoElement,
        hint: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(switch) = self.render_mode_switch(cx) else {
            return form_field(self.strings.save_dir.clone(), control, hint, cx);
        };
        let spacing = active_theme(cx).tokens().spacing;
        v_flex()
            .w_full()
            .min_w_0()
            .gap(spacing.xs + spacing.xxs)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(spacing.md)
                    .child(field_label(self.strings.save_dir.clone(), cx).flex_none())
                    .child(switch),
            )
            .child(control)
            .when_some(hint, |this, hint| this.child(field_hint(hint, cx)))
    }

    /// 保存目录：分类下拉 + 路径组合框 + 浏览（纯图标）；远端目标只有路径输入与目标说明；
    /// 云端离线只有去向说明卡片。
    fn render_save_dir(&self, cx: &mut Context<Self>) -> Div {
        let browse = Button::new("new-download-browse")
            .outline()
            .icon(FluxIcon::FolderOpen)
            .control_icon(cx)
            .tooltip(self.strings.browse.clone());
        if self.offline {
            // 文件落在 FluxCloud，没有保存目录可选；说明去向与取回方式。
            let theme = active_theme(cx);
            let tokens = theme.tokens().clone();
            let extended = theme.extended().clone();
            let control = theme.density().control;
            let notice = card(cx).bg(extended.colors.chrome).child(
                h_flex()
                    .min_h(control)
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .px(tokens.spacing.md)
                    .py(tokens.spacing.sm)
                    .child(
                        Icon::new(FluxIcon::CloudCog)
                            .flex_none()
                            .size(extended.icon.md)
                            .text_color(tokens.colors.muted_foreground),
                    )
                    .child(
                        field_hint(self.strings.offline_hint.clone(), cx)
                            .flex_1()
                            .min_w_0(),
                    ),
            );
            return self.save_field(notice, None, cx);
        }
        if self.target != DispatchTarget::Local {
            let entry = self.target_entry();
            let invalid =
                entry.filter(|entry| self.remote_dir_check(entry, cx) == RemoteDirCheck::Invalid);
            let control = input_with_action(
                Input::new(&self.remote_save_dir)
                    .control(cx)
                    .w_full()
                    .disabled(entry.is_none()),
                browse.disabled(true),
                cx,
            );
            let field = self.save_field(
                control,
                entry
                    .filter(|_| invalid.is_none())
                    .map(|_| self.strings.remote_dir_hint.clone()),
                cx,
            );
            return field
                .when_some(invalid, |this, entry| {
                    this.child(field_error(
                        self.strings.path_invalid_text(entry.path_style),
                        cx,
                    ))
                })
                .children(entry.map(|entry| field_hint(self.remote_target_hint(entry), cx)));
        }
        let control = input_with_action(
            self.render_save_dir_input(cx),
            browse.disabled(self.picking).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    this.pick_save_dir(window, cx);
                },
            )),
            cx,
        );
        self.save_field(control, None, cx)
            .when_some(self.subfolder_target(cx), |field, dir| {
                field.child(self.render_subfolder_toggle(dir, cx))
            })
            .children(self.render_file_conflict_warning(cx))
    }

    /// 「按名称使用子文件夹」：与上方输入框左右对齐的紧凑开关行（不进 `option_group`，所以不用
    /// 带卡片内边距的 `option_row`）；开启时下方中间省略显示实际目录。
    fn render_subfolder_toggle(&self, dir: String, cx: &mut Context<Self>) -> Div {
        let tokens = active_theme(cx).tokens().clone();
        let title = self
            .translator
            .read(cx)
            .text("useSuggestedSubfolder")
            .to_owned();
        v_flex()
            .w_full()
            .min_w_0()
            .gap(tokens.spacing.xxs)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .text_color(tokens.colors.foreground)
                            .child(title),
                    )
                    .child(
                        Switch::new("new-download-use-suggested-subfolder")
                            .small()
                            .checked(self.use_subfolder)
                            .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                this.use_subfolder = *checked;
                                this.sync_preflight(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .when(self.use_subfolder, |row| {
                row.child(field_hint(dir, cx).min_w_0().text_ellipsis_middle())
            })
    }

    /// 下拉候选（偏好关闭时为空）：先列当前分类记住的目录，再列全局历史，排除当前输入。
    fn save_dir_choices(&self, cx: &App) -> Vec<SharedString> {
        let Some(history) = self.context.save_dir_history.as_deref() else {
            return Vec::new();
        };
        let category = self
            .memory_category()
            .zip(self.context.category_save_dir_history.as_ref())
            .and_then(|(category, memory)| memory.get(category))
            .map_or(&[][..], Vec::as_slice);
        save_dir_choices(category, history, &self.save_dir.read(cx).value())
            .into_iter()
            .map(|dir| SharedString::from(dir.to_owned()))
            .collect()
    }

    /// 保存目录输入 + 历史下拉（迅雷式组合框）：输入框照常手输，按下输入框即在其正下方
    /// 展开与输入框等宽的最近目录列表；点外部或选中一项收起。没有可选目录时只是普通输入框。
    fn render_save_dir_combo(&self, cx: &mut Context<Self>) -> AnyElement {
        let choices = self.save_dir_choices(cx);
        let mut input = Input::new(&self.save_dir).control(cx).w_full();
        if choices.is_empty() {
            return input.into_any_element();
        }
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        input = input.suffix(
            Icon::new(FluxIcon::ChevronDown)
                .size(extended.icon.sm)
                .text_color(tokens.colors.muted_foreground),
        );
        let bounds = self.save_dir_bounds.clone();
        let open = self.save_dir_menu_open && !self.picking;
        div()
            .relative()
            .w_full()
            .child({
                let bounds = bounds.clone();
                // 记录组合框窗口坐标（无命中区域，不拦截鼠标）。
                canvas(move |rect, _, _| bounds.set(rect), |_, (), _, _| {})
                    .absolute()
                    .size_full()
            })
            // 捕获阶段：输入框自身会消费按下事件，冒泡阶段收不到。
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Left && !this.save_dir_menu_open {
                    this.save_dir_menu_open = true;
                    cx.notify();
                }
            }))
            .child(input)
            .when(open, |this| {
                let hover = extended.colors.row_hover;
                let rows: Vec<_> = choices
                    .into_iter()
                    .enumerate()
                    .map(|(index, dir)| {
                        let label = dir.clone();
                        div()
                            .id(("new-download-save-dir-choice", index))
                            .w_full()
                            .px(tokens.spacing.sm)
                            .py(tokens.spacing.xs)
                            .rounded(tokens.radius.md)
                            .cursor_pointer()
                            .truncate()
                            .hover(move |style| style.bg(hover))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                let value = dir.clone();
                                this.category_dir_manually_edited = true;
                                this.use_subfolder = false;
                                this.save_dir
                                    .update(cx, |input, cx| input.set_value(value, window, cx));
                                this.sync_preflight(window, cx);
                                this.save_dir_menu_open = false;
                                cx.notify();
                            }))
                            .child(label)
                    })
                    .collect();
                this.child(
                    deferred(
                        v_flex()
                            .id("new-download-save-dir-choices")
                            .occlude()
                            .absolute()
                            .top_full()
                            .left_0()
                            .w_full()
                            .mt(tokens.spacing.xxs)
                            .p(tokens.spacing.xxs)
                            .max_h(px(SAVE_DIR_MENU_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .popover_style(cx)
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .children(rows)
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &MouseDownEvent, _, cx| {
                                    // 按在输入框上由捕获处理保持展开，其余位置收起。
                                    if !bounds.get().contains(&event.position) {
                                        this.save_dir_menu_open = false;
                                        cx.notify();
                                    }
                                },
                            )),
                    )
                    .with_priority(1),
                )
            })
            .into_any_element()
    }

    /// 常用项在前（链接 → 文件 → 保存目录），其余收进默认折叠的「高级选项」。
    fn render_form(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tokens = active_theme(cx).tokens().clone();
        let advanced = self.routed_advanced_options(cx);
        let translator = self.translator.read(cx);
        let route_issue = self
            .capture_target_block()
            .or_else(|| {
                self.entries
                    .iter()
                    .find_map(|entry| self.capture_for(&entry.url)?.routing_error.as_deref())
            })
            .map(|key| translator.text(key).to_owned());
        let options_issue = (!advanced.is_empty()).then(|| {
            translator.text_with(
                "captureRoutingOptionsBlocked",
                &[("options", &advanced.join(", "))],
            )
        });
        let remaining = (self.capture_groups_remaining > 0).then(|| {
            translator.text_with(
                "captureRoutingGroupsRemaining",
                &[("count", &self.capture_groups_remaining.to_string())],
            )
        });
        form(cx)
            .px(tokens.spacing.lg)
            .pt(tokens.spacing.md)
            .pb(tokens.spacing.lg)
            .children(remaining.map(|text| field_hint(text, cx)))
            .children(route_issue.map(|text| field_error(text, cx)))
            .children(options_issue.map(|text| field_error(text, cx)))
            .children(self.render_recording_switch(cx))
            .when_some(self.recording_url.as_ref(), |form, input| {
                form.child(self.render_recording_url(input, cx)).when(
                    self.recording_header_conflict(cx),
                    |form| {
                        form.child(field_error(
                            format!(
                                "{}: {} (Range / If-Range)",
                                self.strings.headers,
                                self.translator.read(cx).text("localServiceInvalidArgument")
                            ),
                            cx,
                        ))
                    },
                )
            })
            .when(self.recording_url.is_none(), |form| {
                form.child(self.render_urls(cx))
                    .children(self.render_file_card(window, cx))
            })
            .child(self.render_save_dir(cx))
            .children(
                (self.offline || self.target_entry().is_none() || !advanced.is_empty())
                    .then(|| self.render_advanced(cx)),
            )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> Div {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let enabled = self.can_submit(cx);
        let later_queue = self.queue_label(fluxdown_protocol::LATER_QUEUE_ID);
        let start_queue = self.queue_label(&self.context.queue_id);
        // 分体按钮：两半统一控件高度（`Size::Size` 让右侧箭头半成为 `density.control` 见方，
        // 文字取 `text_base` = 13px），左半主按钮再经 `control` 统一内边距。
        let split_size = Size::Size(theme.density().control);
        h_flex()
            .w_full()
            .flex_none()
            .px(tokens.spacing.lg)
            .py(tokens.spacing.md)
            .items_center()
            .gap(tokens.spacing.sm)
            .bg(theme.pane(Pane::Chrome))
            .border_t(theme.extended().stroke.thin)
            .border_color(theme.extended().colors.hairline)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .children(self.render_target_picker(cx)),
            )
            .child(
                Button::new("new-download-cancel")
                    .outline()
                    .label(self.strings.cancel.clone())
                    .control(cx)
                    .on_click(|_, window, _| window.remove_window()),
            )
            .children(if self.is_remote() {
                // 下发与云端离线只有「立即开始」：没有队列，也没有稍后下载。
                let (id, label) = if self.offline {
                    (
                        "new-download-start-offline",
                        self.strings.offline_submit.clone(),
                    )
                } else {
                    (
                        "new-download-start-remote",
                        self.strings.format_start(self.entries.len()),
                    )
                };
                vec![
                    Button::new(id)
                        .primary()
                        .label(label)
                        .control(cx)
                        .disabled(!enabled)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.submit(false, None, window, cx);
                        }))
                        .into_any_element(),
                ]
            } else {
                vec![
                    DropdownButton::new("new-download-later")
                        .outline()
                        .with_size(split_size)
                        .disabled(!enabled)
                        .button(
                            Button::new("new-download-later-main")
                                .label(self.strings.download_later.clone())
                                .control(cx)
                                .tooltip(self.strings.format_later_tooltip(&later_queue))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.submit(true, None, window, cx);
                                })),
                        )
                        .dropdown_menu_with_anchor(Anchor::TopRight, self.queue_menu(true, cx))
                        .into_any_element(),
                    DropdownButton::new("new-download-start")
                        .primary()
                        .with_size(split_size)
                        .disabled(!enabled)
                        .button(
                            Button::new("new-download-start-main")
                                .label(if self.recording_url.is_some() {
                                    self.strings.record_http_flv.clone()
                                } else {
                                    self.strings.format_start(self.entries.len())
                                })
                                .control(cx)
                                .tooltip(self.strings.format_start_tooltip(&start_queue))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.submit(false, None, window, cx);
                                })),
                        )
                        .dropdown_menu_with_anchor(Anchor::TopRight, self.queue_menu(false, cx))
                        .into_any_element(),
                ]
            })
    }
}

impl Render for NewDownloadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = active_theme(cx).pane(Pane::Surface);
        if let Some(manifest) = &self.manifest {
            return div().size_full().child(manifest.clone()).into_any_element();
        }
        if self.preview_gate.is_active() {
            return self.render_preview(cx).into_any_element();
        }
        // 表单区用 surface（白），与设置窗口内容区一致；底栏是独立的 chrome 区域，各着色一次。
        v_flex()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(surface)
                    .child(self.height_fit.scroll_probe())
                    // 滚动元素自身被设为 `min_h_full`（撑满槽位），探针必须量内层表单的
                    // 自然高度，否则永远等于槽位高度、窗口不会收缩。
                    .child(
                        div()
                            .child(
                                self.render_form(window, cx)
                                    .relative()
                                    .child(self.height_fit.form_probe()),
                            )
                            .overflow_y_scrollbar(),
                    ),
            )
            .child(self.render_footer(cx))
            .into_any_element()
    }
}

fn restore_removed_capture_target(
    inferred: &mut Option<(DispatchTarget, DispatchTarget)>,
    captures: &[PendingCaptureDto],
    entries: &[UrlEntry],
    ranges: &UrlRangeExpansion,
) -> Option<DispatchTarget> {
    // Overflow clears every parsed row, not the links in the editor.
    if ranges.limit_exceeded {
        return None;
    }
    let suggested = inferred.as_ref()?.0.to_pref();
    if captures.iter().any(|capture| {
        capture.suggested_target.as_deref() == Some(suggested.as_str())
            && entries.iter().any(|entry| entry.url == capture.url)
    }) {
        return None;
    }
    inferred.take().map(|(_, previous)| previous)
}

fn capture_delegation_block(
    offline: bool,
    target: &DispatchTarget,
    entries: &[UrlEntry],
    captures: &[PendingCaptureDto],
) -> Option<&'static str> {
    const REASON: &str = "captureRoutingContextRequired";
    ((offline || *target != DispatchTarget::Local)
        && captures.iter().any(|capture| {
            (capture.routing_error.as_deref() == Some(REASON)
                || (!offline
                    && (capture.save_dir_explicit
                        || capture.has_cookies
                        || !capture.referrer.trim().is_empty()
                        || !capture.header_names.is_empty())))
                && entries.iter().any(|entry| entry.url == capture.url)
        }))
    .then_some(REASON)
}

/// 扩展名匹配（忽略大小写），文件选择器不支持按类型过滤时在结果上兜底。
fn has_extension(path: &std::path::Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

#[cfg(test)]
mod context_tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::model::devices::DeviceKind;

    #[test]
    fn correcting_an_oversized_range_keeps_the_original_capture_destination() {
        let url = "https://host.test/captured.zip";
        let mut captures = vec![
            serde_json::from_value(json!({
                "transactionId": "capture", "url": url, "createdAtUnixMs": 0,
                "suggestedTarget": "cloud:rule"
            }))
            .unwrap(),
        ];
        let mut inferred = Some((cloud("rule"), cloud("remembered")));
        let oversized = parse_manual_input(
            &format!("{url}\nhttps://host.test/[0-1000]"),
            &HashSet::new(),
            |_| false,
        );
        assert!(oversized.ranges.limit_exceeded);
        let corrected = parse_manual_input(url, &HashSet::new(), |_| false);
        for draft in [&oversized, &corrected] {
            assert_eq!(
                restore_removed_capture_target(
                    &mut inferred,
                    &captures,
                    &draft.entries,
                    &draft.ranges,
                ),
                None
            );
        }
        let (items, dismissed) = build_remote_items(
            &corrected.entries,
            "",
            &mut captures,
            &Default::default(),
            inferred.is_some(),
            || "cloud:remembered".into(),
        );
        assert!(dismissed.is_empty());
        assert_eq!(items[0].url, url);
        assert_eq!(
            items[0].capture_route,
            Some(("capture".into(), "cloud:rule".into()))
        );
        assert_eq!(
            restore_removed_capture_target(&mut inferred, &captures, &[], &corrected.ranges),
            Some(cloud("remembered"))
        );
    }

    #[test]
    fn context_required_capture_is_local_only_even_in_cloud_offline_mode() {
        let blocked: PendingCaptureDto = serde_json::from_value(json!({
            "transactionId": "blocked",
            "url": "https://example.com/private.zip",
            "createdAtUnixMs": 0,
            "routingError": "captureRoutingContextRequired"
        }))
        .unwrap();
        let captures = [blocked];
        let mut entries = vec![capture_entry("https://example.com/public.zip", "")];
        let local = DispatchTarget::Local;
        assert_eq!(
            capture_delegation_block(true, &local, &entries, &captures),
            None
        );

        entries.push(capture_entry(&captures[0].url, ""));
        for (offline, target) in [(true, local.clone()), (false, cloud("phone"))] {
            assert_eq!(
                capture_delegation_block(offline, &target, &entries, &captures),
                Some("captureRoutingContextRequired")
            );
        }
        assert_eq!(
            capture_delegation_block(false, &local, &entries, &captures),
            None
        );
    }

    fn device(id: &str) -> DeviceEntry {
        DeviceEntry {
            id: id.to_owned(),
            kind: DeviceKind::Cloud,
            link_fingerprint: None,
            link_online: None,
            label: id.to_owned(),
            online: Some(true),
            default_save_dir: None,
            path_style: None,
        }
    }

    #[test]
    fn offline_accepts_only_http_and_magnet_links() {
        for url in [
            "https://example.com/a.iso",
            "HTTP://EXAMPLE.COM/a",
            "magnet:?xt=urn:btih:ABCDEF",
        ] {
            assert!(offline_link_supported(url), "{url}");
        }
        for url in [
            "ftp://example.com/a.iso",
            "ed2k://|file|a.iso|1|ABC|/",
            "thunder://QUFodHRw",
            "htt",
            "下载://中文",
        ] {
            assert!(!offline_link_supported(url), "{url}");
        }
    }

    #[test]
    fn offline_rejects_segmented_stream_manifests_by_path_suffix() {
        for url in [
            "https://v.example.com/live/index.m3u8",
            "http://v.example.com/a/LIST.M3U",
            "https://v.example.com/a/manifest.MPD",
            "https://v.example.com/a.m3u8?token=abc&exp=1",
            "https://v.example.com/a.mpd#t=10",
            "https://v.example.com/视频/列表.m3u8",
        ] {
            assert!(!offline_link_supported(url), "{url}");
        }
        let long_query = format!("https://v.example.com/a.m3u8?{}", "q=é&".repeat(50_000));
        assert!(!offline_link_supported(&long_query));
        // 后缀只出现在查询串、片段、主机名里，或只是文件名的一部分：照常受理。
        for url in [
            "https://v.example.com/a.mp4?file=b.m3u8",
            "https://v.example.com/a.mp4#b.mpd",
            "https://stream.m3u8",
            "https://v.example.com?x=/a.m3u8",
            "https://v.example.com/a.m3u8.zip",
            "https://v.example.com/a.mpdx",
            "magnet:?xt=urn:btih:ABCDEF&dn=a.m3u8",
        ] {
            assert!(offline_link_supported(url), "{url}");
        }
    }

    /// `last` = 上次目标记忆；`remember` = 记忆开关（`None` = 未设置）；`selected` = 侧栏选中设备。
    fn target_for(
        last: Option<&str>,
        remember: Option<bool>,
        selected: Option<&str>,
        targets: Vec<DeviceEntry>,
    ) -> DispatchTarget {
        let mut preferences = BTreeMap::new();
        if let Some(last) = last {
            preferences.insert(LAST_DOWNLOAD_TARGET_PREF.to_owned(), json!(last));
        }
        if let Some(remember) = remember {
            preferences.insert(REMEMBER_LAST_TARGET_PREF.to_owned(), json!(remember));
        }
        build_new_download_context(
            &BTreeMap::new(),
            "/data",
            &preferences,
            &[],
            None,
            selected,
            targets,
        )
        .target
    }

    fn cloud(id: &str) -> DispatchTarget {
        DispatchTarget::Cloud(id.to_owned())
    }

    #[test]
    fn last_target_ignored_unless_remember_enabled() {
        for remember in [None, Some(false)] {
            assert_eq!(
                target_for(Some("cloud:phone"), remember, None, vec![device("phone")]),
                DispatchTarget::Local
            );
        }
    }

    #[test]
    fn last_target_restored_when_remember_enabled() {
        assert_eq!(
            target_for(Some("cloud:phone"), Some(true), None, vec![device("phone")]),
            cloud("phone")
        );
        // 记录的设备已不在候选里：回退本机。
        assert_eq!(
            target_for(
                Some("cloud:phone"),
                Some(true),
                None,
                vec![device("tablet")]
            ),
            DispatchTarget::Local
        );
    }

    #[test]
    fn sidebar_device_overrides_remembered_target_regardless_of_switch() {
        for remember in [None, Some(false), Some(true)] {
            let targets = vec![device("dev-a"), device("dev-b")];
            assert_eq!(
                target_for(Some("cloud:dev-a"), remember, Some("dev-b"), targets),
                cloud("dev-b")
            );
        }
    }

    #[test]
    fn sidebar_local_overrides_remembered_remote_target() {
        assert_eq!(
            target_for(
                Some("cloud:dev-a"),
                Some(true),
                Some(crate::model::SidebarSelection::LOCAL_DEVICE),
                vec![device("dev-a")]
            ),
            DispatchTarget::Local
        );
    }

    #[test]
    fn sidebar_all_or_missing_device_falls_back_to_gated_memory() {
        for selected in [crate::model::SidebarSelection::ALL_DEVICES, "gone"] {
            assert_eq!(
                target_for(
                    Some("cloud:dev-a"),
                    Some(true),
                    Some(selected),
                    vec![device("dev-a")]
                ),
                cloud("dev-a")
            );
            assert_eq!(
                target_for(
                    Some("cloud:dev-a"),
                    None,
                    Some(selected),
                    vec![device("dev-a")]
                ),
                DispatchTarget::Local
            );
            assert_eq!(
                target_for(None, Some(true), Some(selected), vec![device("dev-a")]),
                DispatchTarget::Local
            );
        }
    }
}
