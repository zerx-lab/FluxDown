//! 订阅向导：仅显式预览才读取来源，目录绑定由本机授权管理。

mod access;
mod fields;
#[cfg(test)]
mod folder_flow_tests;
mod preview;
mod remote;
mod source;

use preview::{Preview, same_request};
use remote::{Challenge, Intent, TemporaryLogin};
use source::{Auth, Directory, Kind};

use std::sync::Arc;

use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, PluginDto, QueueDto, RpcErrorData, RssItemDto, RssSourceDto,
    RssValidateRequest, RssValidateResponse, method,
};
use fluxdown_ui_components::{
    BusyExt as _, ControlExt as _, FluxIcon, card, dialog_scroll_body, dialog_title,
    dropdown_trigger, field_error, field_hint, form, form_field, form_row, option_group,
    option_row, segmented_tabs,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, FontWeight,
    IntoElement, ParentElement, PathPromptOptions, Render, SharedString, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, Icon, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};

use crate::{
    RssPort,
    provider::{
        BUILTIN_PROVIDER_ID, FOLDER, ProviderChoice, ProviderKind, directory_provider,
        normalize_provider_id, provider_choices, validate_provider_config,
    },
};

/// 下拉按钮宽度（随字号缩放的基准值）：短选项。
const SELECT_WIDTH: f32 = 180.;
/// 选项是一句说明时的下拉按钮宽度。
const WIDE_SELECT_WIDTH: f32 = 280.;

const INTERVALS: [i32; 7] = [10, 30, 60, 120, 360, 720, 1440];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Basic,
    Filter,
    Advanced,
}

/// 验证结果绑定其实际请求参数；输入发生变化后旧结果不能授权创建新 URL。
struct ValidatedFeed {
    request: RssValidateRequest,
    title: String,
    items: Vec<RssItemDto>,
    filter: Option<serde_json::Value>,
}

struct Editor {
    translator: Entity<Translator>,
    port: Arc<dyn RssPort>,
    existing: Option<RssSourceDto>,
    queues: Vec<QueueDto>,
    default_dir: String,
    choices: Vec<ProviderChoice>,
    provider_id: String,
    tab: Tab,
    name: Entity<InputState>,
    url: Entity<InputState>,
    provider_config: Entity<InputState>,
    directory: Directory,
    login: Option<TemporaryLogin>,
    challenge: Option<Challenge>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    include_existing: bool,
    revision: u64,
    save_dir: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    size_min: Entity<InputState>,
    size_max: Entity<InputState>,
    cookies: Entity<InputState>,
    user_agent: Entity<InputState>,
    proxy: Entity<InputState>,
    max_per_fetch: Entity<InputState>,
    interval: i32,
    queue_id: String,
    enabled: bool,
    auto_download: bool,
    start_paused: bool,
    use_regex: bool,
    smart_episode: bool,
    send_referer: bool,
    notify_on_download: bool,
    validating: bool,
    saving: bool,
    picking_dir: bool,
    preview: Preview,
    error: Option<String>,
}

/// 打开编辑器时下载服务的队列、默认下载目录与插件。
pub(super) struct HostData {
    pub(super) queues: Vec<QueueDto>,
    pub(super) default_dir: String,
    pub(super) plugins: Vec<PluginDto>,
}

pub(super) fn open_editor(
    translator: Entity<Translator>,
    port: Arc<dyn RssPort>,
    source: Option<RssSourceDto>,
    host: HostData,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(
        translator
            .read(cx)
            .text(if source.is_some() {
                "rssManageTitle"
            } else {
                "rssAddSource"
            })
            .to_owned(),
    );
    let editor = cx.new(|cx| Editor::new(translator, port, source, host, window, cx));
    let url = editor.read(cx).url.clone();
    let editor_unbound = editor.read(cx).directory.selected.is_none();
    if cfg!(target_os = "macos") {
        editor.update(cx, |this, cx| this.load_folders(cx));
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        let editor = editor.clone();
        let cancel = editor.clone();
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(active_theme(cx).text_extent(640.))
            .overlay_closable(false)
            .keyboard(!editor.read(cx).saving)
            .on_cancel(move |_, _, cx| cancel.update(cx, |this, cx| this.cancel(cx)))
            .close_button(false)
            .content(move |content, _, _| content.min_h_0().child(editor.clone()))
    });
    if editor_unbound {
        url.update(cx, |input, cx| input.focus(window, cx));
    }
}

impl Editor {
    fn new(
        translator: Entity<Translator>,
        port: Arc<dyn RssPort>,
        existing: Option<RssSourceDto>,
        host: HostData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let HostData {
            queues,
            default_dir,
            plugins,
        } = host;
        let source = existing.as_ref();
        let mut input = |value: String, hint: &'static str, cx: &mut Context<Self>| {
            let placeholder = translator.read(cx).text(hint).to_owned();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(placeholder)
            })
        };
        let name = input(
            source.map_or_else(String::new, |s| s.name.clone()),
            "rssNameHint",
            cx,
        );
        let url = input(
            source
                .filter(|s| s.provider_id != FOLDER)
                .map_or_else(String::new, |s| s.url.clone()),
            if cfg!(target_os = "macos") {
                "rssRemoteAddressHint"
            } else {
                "rssUrlHint"
            },
            cx,
        );
        let provider_config = input(
            source
                .filter(|s| !directory_provider(&s.provider_id))
                .map_or_else(String::new, |s| s.provider_config.clone()),
            "rssProviderConfigPlaceholder",
            cx,
        );
        let save_dir = input(
            source.map_or_else(String::new, |s| s.save_dir.clone()),
            "rssSaveDirHint",
            cx,
        );
        let include = input(
            source.map_or_else(String::new, |s| s.include_pattern.clone()),
            "rssIncludeHint",
            cx,
        );
        let exclude = input(
            source.map_or_else(String::new, |s| s.exclude_pattern.clone()),
            "rssExcludeHint",
            cx,
        );
        let size_min = input(
            source.map_or_else(String::new, |s| format_size(s.size_min_bytes)),
            "rssSizeMinLabel",
            cx,
        );
        let size_max = input(
            source.map_or_else(String::new, |s| format_size(s.size_max_bytes)),
            "rssSizeMaxLabel",
            cx,
        );
        let cookies = input(
            source.map_or_else(String::new, |s| s.cookies.clone()),
            "rssCookiesHint",
            cx,
        );
        let user_agent = input(
            source.map_or_else(String::new, |s| s.user_agent.clone()),
            "rssInheritGlobalHint",
            cx,
        );
        let proxy = input(
            source.map_or_else(String::new, |s| s.proxy_url.clone()),
            "rssInheritGlobalHint",
            cx,
        );
        let max_per_fetch = input(
            source.map_or_else(
                || "20".to_owned(),
                |s| {
                    if s.max_per_fetch <= 0 {
                        "20".to_owned()
                    } else {
                        s.max_per_fetch.to_string()
                    }
                },
            ),
            "rssMaxPerFetchLabel",
            cx,
        );
        let username = input(String::new(), "rssFtpUsername", cx);
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        for field in [&provider_config, &cookies, &user_agent, &proxy] {
            cx.subscribe(field, |this, field, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if field == this.cookies || field == this.provider_config {
                        this.preview.bind_credentials(this.url.read(cx).value());
                    }
                    if field == this.provider_config {
                        this.include_existing = false;
                    }
                    this.invalidate();
                    cx.notify();
                }
            })
            .detach();
        }
        for field in [&username, &password] {
            cx.subscribe_in(
                field,
                window,
                |this, field, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) && this.directory.auth == Auth::Account {
                        if field == &this.username && this.kind(cx).optional_test() {
                            this.directory.recursive = false;
                            if !this.password.read(cx).value().is_empty() {
                                this.password
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                            }
                        }
                        this.invalidate();
                        cx.notify();
                    }
                },
            )
            .detach();
        }
        cx.subscribe_in(&url, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.discard_grant(cx);
                this.change_address(window, cx);
                this.reset_auth(window, cx);
                this.directory.allow_bt = false;
                this.directory.recursive = false;
                this.invalidate();
                this.include_existing = false;
                this.sync_output_placeholder(window, cx);
                cx.notify();
            }
        })
        .detach();
        for field in [
            &name,
            &save_dir,
            &include,
            &exclude,
            &size_min,
            &size_max,
            &max_per_fetch,
        ] {
            cx.subscribe(field, |this, field, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    // 授权同时固定保存目录，改了就要重新授权。
                    if field == this.save_dir && this.kind(cx).local() {
                        this.discard_grant(cx);
                        this.invalidate();
                    } else if this.kind(cx).optional_test() {
                        this.invalidate();
                    }
                    cx.notify();
                }
            })
            .detach();
        }
        cx.on_release(|this: &mut Self, cx| this.discard_temporary(cx))
            .detach();
        cx.observe(&translator, |_, _, cx| cx.notify()).detach();
        let directory = Directory::new(source.filter(|_| cfg!(target_os = "macos")));
        let provider_id =
            match normalize_provider_id(source.map_or("", |s| s.provider_id.as_str())) {
                id if directory_provider(id) => BUILTIN_PROVIDER_ID,
                other => other,
            }
            .to_owned();
        let choices = provider_choices(&plugins, &provider_id);
        let queue_id = source
            .map(|s| s.queue_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| fluxdown_protocol::MAIN_QUEUE_ID.to_owned());
        Self {
            translator,
            port,
            tab: Tab::Basic,
            interval: source.map_or(30, |s| {
                if s.interval_minutes <= 0 {
                    30
                } else {
                    s.interval_minutes
                }
            }),
            queue_id,
            enabled: source.is_none_or(|s| s.enabled),
            auto_download: source.is_none_or(|s| s.auto_download),
            start_paused: source.is_some_and(|s| s.start_paused),
            use_regex: source.is_some_and(|s| s.use_regex),
            smart_episode: source.is_some_and(|s| s.smart_episode),
            send_referer: source.is_none_or(|s| s.send_referer),
            notify_on_download: source.is_none_or(|s| s.notify_on_download),
            queues,
            default_dir,
            choices,
            provider_id,
            name,
            preview: Preview::new(url.read(cx).value()),
            url,
            provider_config,
            directory,
            login: None,
            challenge: None,
            username,
            password,
            include_existing: source.is_some_and(source::initial_history),
            revision: 0,
            existing,
            save_dir,
            include,
            exclude,
            size_min,
            size_max,
            cookies,
            user_agent,
            proxy,
            max_per_fetch,
            validating: false,
            saving: false,
            picking_dir: false,
            error: None,
        }
    }

    fn t(&self, key: &str, cx: &App) -> SharedString {
        SharedString::from(self.translator.read(cx).text(key).to_owned())
    }

    fn value(field: &Entity<InputState>, cx: &App) -> String {
        field.read(cx).value().trim().to_owned()
    }

    fn kind(&self, cx: &App) -> Kind {
        if self.directory.selected.is_some() {
            return if self.directory.folder().is_some_and(|folder| {
                Kind::detect(&folder.path, BUILTIN_PROVIDER_ID) == Kind::Share
            }) {
                Kind::Share
            } else {
                Kind::Folder
            };
        }
        Kind::detect(&self.url.read(cx).value(), &self.provider_id)
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.challenge = None;
        self.preview.validated = None;
        self.error = None;
        self.directory.confirming_revoke = false;
        self.directory.revoked = false;
    }

    fn request(&self, cx: &App) -> RssValidateRequest {
        let kind = self.kind(cx);
        let source_id = self.existing.as_ref().map(|s| s.source_id.clone());
        if kind.directory() {
            return self
                .directory
                .request(kind, &self.url.read(cx).value(), source_id);
        }
        RssValidateRequest {
            discover: cfg!(target_os = "macos") && kind == Kind::Feed,
            discovery_page: self.preview.discovery_page().map(str::to_owned),
            source_id,
            provider_id: self.provider_id.clone(),
            provider_config: if kind == Kind::Plugin {
                Self::value(&self.provider_config, cx)
            } else {
                String::new()
            },
            url: Self::value(&self.url, cx),
            cookies: Self::value(&self.cookies, cx),
            user_agent: Self::value(&self.user_agent, cx),
            proxy_url: Self::value(&self.proxy, cx),
        }
    }

    fn eligible(&self, cx: &App) -> bool {
        let kind = self.kind(cx);
        if kind.optional_test() {
            return self.directory.auth != Auth::Account
                || (!self.username.read(cx).value().trim().is_empty()
                    && !self.password.read(cx).value().is_empty());
        }
        if kind == Kind::Invalid
            || (kind.local() && self.directory.folder().is_none())
            || (kind == Kind::Ftp && self.directory.auth == Auth::Account)
        {
            return false;
        }
        let request = self.request(cx);
        self.preview.eligible(&request, self.existing.as_ref())
    }

    /// 插件 provider 的配置必须留空或为合法 JSON；非法时回到基础页提示。
    fn check_provider_config(&mut self, cx: &mut Context<Self>) -> bool {
        if self.provider_id == BUILTIN_PROVIDER_ID
            || validate_provider_config(&Self::value(&self.provider_config, cx)).is_some()
        {
            return true;
        }
        self.tab = Tab::Basic;
        self.fail("rssProviderConfigInvalid", cx);
        false
    }

    fn provider_label(&self, choice: &ProviderChoice, cx: &App) -> SharedString {
        match choice.kind {
            ProviderKind::Builtin => self.t("rssSourceAuto", cx),
            ProviderKind::Plugin => SharedString::from(choice.name.clone()),
            ProviderKind::Missing => SharedString::from(choice.id.clone()),
        }
    }

    fn fail(&mut self, key: &str, cx: &mut Context<Self>) {
        self.error = Some(self.t(key, cx).to_string());
        cx.notify();
    }

    fn validate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.validating
            || self.saving
            || self.directory.loading
            || self.preview.needs_choice()
            || !self.check_provider_config(cx)
        {
            return;
        }
        let kind = self.kind(cx);
        if kind.local() && self.directory.folder().is_none() && self.folder_ready(cx) {
            self.authorize(false, window, cx);
            return;
        }
        if kind == Kind::Invalid || (kind.local() && self.directory.folder().is_none()) {
            self.tab = Tab::Basic;
            self.fail(
                if self.drafting_folder(cx) {
                    "rssDesktopOutputRequired"
                } else if kind.local() {
                    "rssFolderUnavailable"
                } else if cfg!(target_os = "macos") {
                    "rssSourceInvalid"
                } else {
                    "webChangeUrlErrInvalidUrl"
                },
                cx,
            );
            return;
        }
        if kind.remote() {
            self.challenge = None;
            self.preview.validated = None;
            if self.prepare_remote(Intent::Test, window, cx) {
                return;
            }
        }
        self.fetch_preview(false, window, cx);
    }

    /// 底栏主按钮。本机目录不必先手动预览：依次授权、检查内容、保存。
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving
            || self.validating
            || self.directory.loading
            || self.directory.confirming_revoke
        {
            return;
        }
        if self.eligible(cx) || !self.folder_ready(cx) {
            self.save(window, cx);
        } else if self.directory.folder().is_none() {
            self.authorize(true, window, cx);
        } else {
            self.fetch_preview(true, window, cx);
        }
    }

    /// 检查来源内容；`save` 为真时检查通过后接着保存。
    fn fetch_preview(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.request(cx);
        let Ok(mut params) = serde_json::to_value(&request) else {
            self.fail("localServiceInvalidArgument", cx);
            return;
        };
        let filter = if self.tab == Tab::Filter {
            let Some(filter) = self.filter(cx) else {
                self.fail("rssInvalidSizeRange", cx);
                return;
            };
            params["filter"] = filter.clone();
            Some(filter)
        } else {
            None
        };
        let revision = self.revision;
        self.validating = true;
        self.preview.begin(self.url.read(cx).value());
        self.error = None;
        cx.notify();
        let future = self.port.call(method::DAEMON_RSS_VALIDATE, params);
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.validating = false;
                // 编辑过程中即使旧请求晚到，也不接受与当前输入不同的结果。
                if this.revision != revision
                    || !same_request(&this.request(cx), &request)
                    || ((request.discover || this.kind(cx).optional_test())
                        && filter.is_some()
                        && this.filter(cx) != filter)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(value) => match serde_json::from_value::<RssValidateResponse>(value) {
                        Ok(response) => {
                            this.receive_preview(request, response, filter, window, cx);
                        }
                        Err(_) if this.kind(cx).optional_test() => {
                            this.fail("rssRemoteTestFailed", cx)
                        }
                        Err(_) if request.discover => this.fail("localServiceActionFailed", cx),
                        Err(error) => this.error = Some(error.to_string()),
                    },
                    Err(error) => this.request_failed(&error, Intent::Test, window, cx),
                }
                if this.preview.validated.is_none() {
                    // 目录可能已被替换：重试时重新授权，不沿用旧授权。
                    this.discard_grant(cx);
                } else if save {
                    this.save(window, cx);
                }
                cx.notify();
            }) else {
                // 订阅视图已释放，结束回调，不再提交后续操作。
                return;
            };
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving
            || self.validating
            || self.directory.loading
            || self.directory.confirming_revoke
        {
            return;
        }
        let request = self.request(cx);
        if request.url.is_empty() {
            self.tab = Tab::Basic;
            self.fail("rssFeedRequired", cx);
            return;
        }
        if !self.check_provider_config(cx) {
            return;
        }
        if !self.eligible(cx) {
            self.tab = Tab::Basic;
            self.fail("rssValidateBeforeSave", cx);
            return;
        }
        let min = match parse_size(&Self::value(&self.size_min, cx)) {
            Some(value) => value,
            None => {
                self.tab = Tab::Filter;
                self.fail("rssInvalidNumber", cx);
                return;
            }
        };
        let max = match parse_size(&Self::value(&self.size_max, cx)) {
            Some(value) => value,
            None => {
                self.tab = Tab::Filter;
                self.fail("rssInvalidNumber", cx);
                return;
            }
        };
        if min > 0 && max > 0 && max < min {
            self.tab = Tab::Filter;
            self.fail("rssInvalidSizeRange", cx);
            return;
        }
        let Some(max_per_fetch) = parse_fetch_limit(&Self::value(&self.max_per_fetch, cx)) else {
            self.tab = Tab::Advanced;
            self.fail("rssInvalidNumber", cx);
            return;
        };
        if self.kind(cx).optional_test() && self.prepare_remote(Intent::Save, window, cx) {
            return;
        }
        let mut source = self.existing.clone().unwrap_or_else(|| RssSourceDto {
            source_id: String::new(),
            provider_id: "rss".to_owned(),
            provider_config: String::new(),
            url: String::new(),
            name: String::new(),
            enabled: true,
            auto_download: true,
            include_existing: false,
            start_paused: false,
            queue_id: String::new(),
            save_dir: String::new(),
            interval_minutes: 30,
            include_pattern: String::new(),
            exclude_pattern: String::new(),
            use_regex: false,
            smart_episode: false,
            size_min_bytes: 0,
            size_max_bytes: 0,
            send_referer: true,
            notify_on_download: true,
            max_per_fetch: 20,
            cookies: String::new(),
            user_agent: String::new(),
            proxy_url: String::new(),
            last_fetch_at: 0,
            last_success_at: 0,
            last_error: String::new(),
            health_code: None,
            fail_count: 0,
            seeded: false,
            position: 0,
            updated_at: 0,
            unread_count: 0,
        });
        source.include_existing = self.include_existing;
        source.provider_id = request.provider_id;
        source.provider_config = request.provider_config;
        source.url = request.url;
        source.name = Self::value(&self.name, cx);
        if self.existing.is_none() && source.name.is_empty() {
            source.name = self
                .preview
                .validated
                .as_ref()
                .map_or_else(String::new, |feed| feed.title.clone());
        }
        source.enabled = self.enabled;
        source.auto_download = self.auto_download;
        source.start_paused = self.start_paused;
        source.interval_minutes = self.interval;
        source.queue_id = self.queue_id.clone();
        source.save_dir = self.directory.folder().map_or_else(
            || Self::value(&self.save_dir, cx),
            |folder| folder.output.clone(),
        );
        source.include_pattern = Self::value(&self.include, cx);
        source.exclude_pattern = Self::value(&self.exclude, cx);
        source.use_regex = self.use_regex;
        source.smart_episode = self.smart_episode;
        source.size_min_bytes = min;
        source.size_max_bytes = max;
        source.cookies = request.cookies;
        source.user_agent = request.user_agent;
        source.proxy_url = request.proxy_url;
        source.max_per_fetch = max_per_fetch;
        source.send_referer = !self.kind(cx).directory() && self.send_referer;
        source.notify_on_download = self.notify_on_download;
        let method = if self.existing.is_some() {
            method::DAEMON_RSS_UPDATE_SOURCE
        } else {
            method::DAEMON_RSS_CREATE_SOURCE
        };
        let Ok(params) = serde_json::to_value(source) else {
            self.fail("localServiceInvalidArgument", cx);
            return;
        };
        self.error = None;
        self.saving = true;
        cx.notify();
        let future = self.port.call(method, params);
        // Window release must not revoke access while the host is committing the source.
        let mut access = access::SaveAccess::take(&mut self.directory, &mut self.login);
        let port = self.port.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let failed = result.is_err();
            if this
                .update_in(cx, |this, window, cx| {
                    this.saving = false;
                    match result {
                        Ok(_) => {
                            window.close_dialog(cx);
                        }
                        Err(error) => {
                            access.restore(&mut this.directory, &mut this.login);
                            this.request_failed(&error, Intent::Save, window, cx);
                            cx.notify();
                        }
                    }
                })
                .is_err()
                && failed
            {
                access.discard(&*port).await;
            }
        })
        .detach();
    }

    fn pick_dir(&mut self, address: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking_dir {
            return;
        }
        self.picking_dir = true;
        let revision = self.revision;
        cx.notify();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = match receiver.await {
                Ok(Ok(Some(paths))) => paths.first().map(|path| path.to_str().map(str::to_owned)),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(_)) => Some(None),
            };

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.picking_dir = false;
                if cfg!(target_os = "macos")
                    && (this.revision != revision || this.saving || this.validating)
                {
                    cx.notify();
                    return;
                }
                match picked {
                    Some(Some(path)) => {
                        let field = if address { &this.url } else { &this.save_dir };
                        field.update(cx, |input, cx| input.set_value(path, window, cx));
                        if address || this.kind(cx).local() {
                            this.discard_grant(cx);
                        }
                        if address {
                            this.change_address(window, cx);
                            this.reset_auth(window, cx);
                            this.directory.recursive = false;
                            this.invalidate();
                            this.sync_output_placeholder(window, cx);
                        } else if this.kind(cx).directory() {
                            this.invalidate();
                        }
                    }
                    Some(None) => this.fail("localServiceInvalidArgument", cx),
                    None => {}
                }
                cx.notify();
            }) else {
                // 编辑器或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    /// 保存目录留空时实际采用的目录：队列目录优先，其次默认下载目录。
    fn fallback_dir(&self) -> SharedString {
        let dir = self
            .queues
            .iter()
            .find(|queue| queue.queue_id == self.queue_id)
            .map(|queue| &queue.default_save_dir)
            .filter(|dir| !dir.trim().is_empty())
            .unwrap_or(&self.default_dir);
        SharedString::from(dir.clone())
    }

    /// 授权要绑定确定的保存目录，因此本机目录的占位文字直接显示留空时的去处。
    fn sync_output_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let fallback = self.fallback_dir();
        let text = if !self.kind(cx).local() {
            self.t("rssSaveDirHint", cx)
        } else if fallback.trim().is_empty() {
            self.t("rssDesktopOutputPlaceholder", cx)
        } else {
            fallback
        };
        self.save_dir
            .update(cx, |input, cx| input.set_placeholder(text, window, cx));
    }

    fn hint(&self, key: &str, cx: &App) -> Div {
        field_hint(self.t(key, cx), cx)
    }

    fn field(&self, key: &str, input: &Entity<InputState>, cx: &App) -> Div {
        form_field(
            self.t(key, cx),
            Input::new(input)
                .control(cx)
                .w_full()
                .disabled((self.validating || self.saving) && self.kind(cx).optional_test()),
            None,
            cx,
        )
    }

    /// 开关行（放进 `option_group`）。
    fn toggle(
        &self,
        id: &'static str,
        key: &str,
        description: &str,
        checked: bool,
        on_change: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        option_row(
            self.t(key, cx),
            Some(self.t(description, cx)),
            Switch::new(id).checked(checked).on_click(cx.listener(
                move |this, checked: &bool, _, cx| {
                    if this.saving || this.validating {
                        return;
                    }
                    on_change(this, *checked);
                    if this.kind(cx).optional_test() {
                        this.invalidate();
                    }
                    cx.notify();
                },
            )),
            cx,
        )
        .into_any_element()
    }

    /// 下拉选择：与输入框同高、限宽，展开的菜单至少与按钮等宽，右侧下拉箭头。
    fn menu(
        &self,
        id: &'static str,
        width: f32,
        label: SharedString,
        choices: Vec<(String, SharedString)>,
        on_select: fn(&mut Self, String, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let width = active_theme(cx).text_extent(width);
        dropdown_trigger(Button::new(id).outline().control(cx), label, cx)
            .w_full()
            .max_w(width)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let menu = menu
                    .min_w(width)
                    .max_w(px(480.))
                    .max_h(px(320.))
                    .scrollable(true);
                choices.iter().fold(menu, |menu, (value, label)| {
                    let this = this.clone();
                    let value = value.clone();
                    menu.item(
                        PopupMenuItem::new(label.clone()).on_click(move |_, window, cx| {
                            let value = value.clone();

                            let Ok(()) = this.update(cx, |this, cx| {
                                if this.saving || this.validating {
                                    return;
                                }
                                on_select(this, value, window, cx);
                                if this.challenge.is_some() {
                                    this.invalidate();
                                }
                                cx.notify();
                            }) else {
                                // 订阅视图已释放，结束回调，不再提交后续操作。
                                return;
                            };
                        }),
                    )
                })
            })
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> Div {
        const TABS: [Tab; 3] = [Tab::Basic, Tab::Filter, Tab::Advanced];
        let labels = ["rssTabBasic", "rssTabFilter", "rssTabAdvanced"].map(|key| self.t(key, cx));
        let selected = TABS.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        let this = cx.weak_entity();
        segmented_tabs(
            "rss-editor-tabs",
            labels,
            selected,
            move |index, _, cx| {
                let Some(tab) = TABS.get(index).copied() else {
                    return;
                };

                let Ok(()) = this.update(cx, |this, cx| {
                    if this.kind(cx).optional_test() {
                        if this.validating || this.saving {
                            return;
                        }
                        if this.tab != tab && this.challenge.is_some() {
                            this.invalidate();
                        }
                    }
                    this.tab = tab;
                    cx.notify();
                }) else {
                    // 订阅视图已释放，结束回调，不再提交后续操作。
                    return;
                };
            },
            cx,
        )
    }

    /// 来源类型：没有任何可用插件 provider 时整行隐藏，界面与仅内置 RSS 时一致。
    fn render_provider_field(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.choices.len() <= 1 {
            return None;
        }
        let current = self.choices.iter().find(|c| c.id == self.provider_id);
        let label = current.map_or_else(
            || SharedString::from(self.provider_id.clone()),
            |choice| self.provider_label(choice, cx),
        );
        let hint = match current.map(|c| c.kind) {
            Some(ProviderKind::Plugin) => Some(self.t("rssProviderPluginHint", cx)),
            Some(ProviderKind::Missing) => Some(SharedString::from(
                self.t("rssProviderUnavailable", cx)
                    .replace("{id}", &self.provider_id),
            )),
            _ => None,
        };
        let options = self
            .choices
            .iter()
            .map(|choice| (choice.id.clone(), self.provider_label(choice, cx)))
            .collect();
        Some(form_field(
            self.t("rssProviderLabel", cx),
            self.menu(
                "rss-editor-provider",
                SELECT_WIDTH,
                label,
                options,
                |this, value, window, cx| {
                    if this.provider_id != value {
                        this.reset_auth(window, cx);
                        this.directory.recursive = false;
                        this.clear_source_credentials(window, cx);
                        this.preview.selection = None;
                        if !cfg!(target_os = "macos")
                            || !preview::ordinary_http(&this.url.read(cx).value())
                        {
                            this.url
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        this.provider_id = value;
                        this.include_existing = false;
                        this.invalidate();
                    }
                },
                cx,
            ),
            hint,
            cx,
        ))
    }

    fn render_basic(&self, cx: &mut Context<Self>) -> Div {
        let kind = self.kind(cx);
        let mut body = self.source_fields(kind, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let tertiary = theme.extended().colors.text_tertiary;
        let queue_label = self
            .queues
            .iter()
            .find(|q| q.queue_id == self.queue_id)
            .map(|queue| match queue.queue_id.as_str() {
                fluxdown_protocol::MAIN_QUEUE_ID => self.t("mainQueue", cx),
                fluxdown_protocol::LATER_QUEUE_ID => self.t("laterQueue", cx),
                _ => SharedString::from(queue.name.clone()),
            })
            .unwrap_or_else(|| SharedString::from(self.queue_id.clone()));
        let choices = self
            .queues
            .iter()
            .map(|queue| {
                let label = match queue.queue_id.as_str() {
                    fluxdown_protocol::MAIN_QUEUE_ID => self.t("mainQueue", cx),
                    fluxdown_protocol::LATER_QUEUE_ID => self.t("laterQueue", cx),
                    _ => SharedString::from(queue.name.clone()),
                };
                (queue.queue_id.clone(), label)
            })
            .collect();
        let intervals = INTERVALS
            .iter()
            .copied()
            .chain((!INTERVALS.contains(&self.interval)).then_some(self.interval))
            .map(|minutes| (minutes.to_string(), self.interval_label(minutes, cx)))
            .collect();

        if let Some(feed) = self
            .preview
            .validated
            .as_ref()
            .filter(|feed| feed.filter.is_none())
        {
            body = body.child(
                card(cx)
                    .flex()
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .px(tokens.spacing.md)
                    .py(tokens.spacing.sm)
                    .child(
                        Icon::new(FluxIcon::CircleCheck)
                            .size(theme.extended().icon.lg)
                            .text_color(theme.extended().colors.success),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(tokens.typography.sm.size)
                                    .line_height(tokens.typography.sm.line_height)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.colors.foreground)
                                    .child(SharedString::from(feed.title.clone())),
                            )
                            .child(
                                div()
                                    .text_size(tokens.typography.xs.size)
                                    .line_height(tokens.typography.xs.line_height)
                                    .text_color(tertiary)
                                    .child(SharedString::from(
                                        self.t("rssWizardFeedSummary", cx)
                                            .replace("{n}", &feed.items.len().to_string()),
                                    )),
                            ),
                    ),
            );
            body = body.child(self.preview_entries(feed, cx));
        }
        let folder =
            kind.local() && (self.drafting_folder(cx) || self.directory.folder().is_some());
        if !folder && !self.eligible(cx) {
            return body;
        }

        let interval_field = form_field(
            self.t("rssIntervalLabel", cx),
            self.menu(
                "rss-editor-interval",
                SELECT_WIDTH,
                self.interval_label(self.interval, cx),
                intervals,
                |this, value, _, _| {
                    if let Ok(value) = value.parse() {
                        this.interval = value;
                    }
                },
                cx,
            ),
            Some(self.t("rssIntervalHint", cx)),
            cx,
        );
        let queue_field = form_field(
            self.t("rssQueueLabel", cx),
            self.menu(
                "rss-editor-queue",
                SELECT_WIDTH,
                queue_label,
                choices,
                |this, value, window, cx| {
                    this.queue_id = value;
                    // 保存目录留空时跟随队列，授权也要跟着换。
                    if this.drafting_folder(cx) && this.save_dir.read(cx).value().trim().is_empty()
                    {
                        this.discard_grant(cx);
                        this.invalidate();
                    }
                    this.sync_output_placeholder(window, cx);
                },
                cx,
            ),
            None,
            cx,
        );
        let allow_bt = kind.local().then(|| {
            self.toggle(
                "rss-allow-bt",
                "rssAllowBt",
                "rssAllowBtHint",
                self.directory.allow_bt,
                |this, value| {
                    this.directory.allow_bt = value;
                    this.invalidate();
                },
                cx,
            )
        });
        let options = option_group(
            [
                self.toggle(
                    "rss-editor-enabled",
                    "rssEnabledLabel",
                    "rssEnabledDesc",
                    self.enabled,
                    |this, v| this.enabled = v,
                    cx,
                ),
                self.toggle(
                    "rss-editor-autodownload",
                    "rssAutoDownloadLabel",
                    "rssAutoDownloadDesc",
                    self.auto_download,
                    |this, v| this.auto_download = v,
                    cx,
                ),
                self.toggle(
                    "rss-editor-paused",
                    "rssStartPausedLabel",
                    "rssStartPausedDesc",
                    self.start_paused,
                    |this, v| this.start_paused = v,
                    cx,
                ),
            ]
            .into_iter()
            .chain(allow_bt),
            cx,
        );

        body.child(self.field("rssNameLabel", &self.name, cx))
            .child(self.scope_field(kind, cx))
            .child(if kind == Kind::Folder && self.directory.watch {
                queue_field
            } else {
                form_row(
                    [
                        interval_field.into_any_element(),
                        queue_field.into_any_element(),
                    ],
                    cx,
                )
            })
            .when(!kind.local(), |body| body.child(self.output_field(cx)))
            .child(options)
    }

    fn interval_label(&self, minutes: i32, cx: &App) -> SharedString {
        let (key, n) = if minutes > 0 && minutes % 60 == 0 {
            ("rssEveryHours", minutes / 60)
        } else {
            ("rssEveryMinutes", minutes)
        };
        SharedString::from(self.t(key, cx).replace("{n}", &n.to_string()))
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> Div {
        form(cx)
            .child(self.field("rssIncludeLabel", &self.include, cx))
            .child(self.field("rssExcludeLabel", &self.exclude, cx))
            .child(form_row(
                [
                    self.field("rssSizeMinLabel", &self.size_min, cx)
                        .into_any_element(),
                    self.field("rssSizeMaxLabel", &self.size_max, cx)
                        .into_any_element(),
                ],
                cx,
            ))
            .child(option_group(
                [
                    self.toggle(
                        "rss-editor-regex",
                        "rssUseRegexLabel",
                        "rssUseRegexDesc",
                        self.use_regex,
                        |this, v| this.use_regex = v,
                        cx,
                    ),
                    self.toggle(
                        "rss-editor-episode",
                        "rssSmartEpisodeLabel",
                        "rssSmartEpisodeDesc",
                        self.smart_episode,
                        |this, v| this.smart_episode = v,
                        cx,
                    ),
                ],
                cx,
            ))
            .child(self.filter_preview(cx))
    }

    fn render_advanced(&self, cx: &mut Context<Self>) -> Div {
        if self.kind(cx).directory() {
            return form(cx)
                .child(self.field("rssMaxPerFetchLabel", &self.max_per_fetch, cx))
                .child(option_group(
                    [self.toggle(
                        "rss-editor-notify",
                        "rssNotifyLabel",
                        "rssNotifyDesc",
                        self.notify_on_download,
                        |this, v| this.notify_on_download = v,
                        cx,
                    )],
                    cx,
                ))
                .child(self.hint("rssSourceLocalOnly", cx));
        }
        form(cx)
            .child(form_field(
                self.t("rssCookiesLabel", cx),
                Input::new(&self.cookies)
                    .control(cx)
                    .w_full()
                    .disabled(self.preview.cross_origin(&self.url.read(cx).value())),
                None,
                cx,
            ))
            .child(self.field("rssUserAgentLabel", &self.user_agent, cx))
            .child(form_row(
                [
                    self.field("rssProxyLabel", &self.proxy, cx)
                        .into_any_element(),
                    self.field("rssMaxPerFetchLabel", &self.max_per_fetch, cx)
                        .into_any_element(),
                ],
                cx,
            ))
            .child(option_group(
                [
                    self.toggle(
                        "rss-editor-referer",
                        "rssSendRefererLabel",
                        "rssSendRefererDesc",
                        self.send_referer,
                        |this, v| this.send_referer = v,
                        cx,
                    ),
                    self.toggle(
                        "rss-editor-notify",
                        "rssNotifyLabel",
                        "rssNotifyDesc",
                        self.notify_on_download,
                        |this, v| this.notify_on_download = v,
                        cx,
                    ),
                ],
                cx,
            ))
    }
}

impl Render for Editor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = active_theme(cx).tokens().clone();
        let body = match self.tab {
            Tab::Basic => self.render_basic(cx),
            Tab::Filter => self.render_filter(cx),
            Tab::Advanced => self.render_advanced(cx),
        };
        let can_save = !self.saving
            && !self.validating
            && !self.directory.loading
            && !self.directory.confirming_revoke
            && (self.eligible(cx) || self.folder_ready(cx));
        // 底栏只放「取消 / 订阅」，右对齐；「验证」已移到订阅链接行内。
        let footer = h_flex()
            .w_full()
            .pt(tokens.spacing.sm)
            .gap(tokens.spacing.sm)
            .items_center()
            .justify_end()
            .child(
                Button::new("rss-editor-cancel")
                    .outline()
                    .label(self.t("cancel", cx))
                    .control(cx)
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.cancel(cx) {
                            window.close_dialog(cx);
                        }
                    })),
            )
            .child(
                Button::new("rss-editor-save")
                    .primary()
                    .label(self.t(
                        if self.existing.is_some() {
                            "confirm"
                        } else {
                            "rssWizardSubscribe"
                        },
                        cx,
                    ))
                    .control(cx)
                    .busy(self.saving)
                    .disabled(!can_save)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)),
                    ),
            );
        // 内容区高度随内容伸缩，超出上限或窗口高度时纵向滚动；标签条、错误行、底栏常驻可见。
        v_flex()
            .w_full()
            .min_h_0()
            .gap(tokens.spacing.lg)
            .child(h_flex().child(self.render_tabs(cx)))
            .child(dialog_scroll_body(
                "rss-editor-body",
                Some(px(460.)),
                // 给滚动条留位，不压住右侧的「浏览」按钮。
                div().pr(tokens.spacing.md).child(body),
                cx,
            ))
            .when_some(self.error.clone(), |root, error| {
                root.child(field_error(SharedString::from(error), cx))
            })
            .child(footer)
    }
}

pub(super) fn remote_error_key(code: &str) -> &'static str {
    match code {
        "remoteExpired" => "remoteErrorExpired",
        "remoteChallengeExpired" => "remoteErrorChallengeExpired",
        "sftpHostKeyRequired" => "remoteErrorHostKeyRequired",
        "sftpHostKeyChanged" => "remoteErrorHostKeyChanged",
        "remoteAuth" => "remoteErrorAuth",
        "remoteProxyAuth" => "remoteErrorProxyAuth",
        "remoteConnection" => "remoteErrorConnection",
        "remoteTls" => "remoteErrorTls",
        "remoteChanged" => "remoteErrorChanged",
        "remoteUnsafe" => "remoteErrorUnsafe",
        "remoteLimit" => "remoteErrorLimit",
        "remoteTimeout" => "remoteErrorTimeout",
        "remoteRestartRequired" => "remoteErrorRestartRequired",
        "remoteCancelled" => "remoteErrorCancelled",
        "folderRemounted" => "remoteErrorFolderRemounted",
        "folderVolumeUnsupported" => "remoteErrorFolderVolume",
        _ => "remoteErrorUnknown",
    }
}

/// 本机目录订阅的失败说明：只有需要用户处理磁盘的两种有专门文案，其余是内部说明。
pub(super) fn folder_error_key(code: &str) -> &'static str {
    match code {
        "folderRemounted" | "folderVolumeUnsupported" => remote_error_key(code),
        _ => "rssDirectoryFailed",
    }
}

pub(super) fn rpc_error(translator: &Translator, error: &RpcErrorData) -> String {
    if let Some(code) = error
        .field
        .as_deref()
        .and_then(|field| field.strip_prefix("subscription."))
    {
        return translator.text(remote_error_key(code)).to_owned();
    }
    // agent 端口不透传服务端 message：按错误码给本地化文案，字段错误附带字段名。
    let key = match (error.reason, error.code) {
        (Some(ErrorReason::SyncInvalidHeaders), _) => "errReasonSyncInvalidHeaders",
        (Some(ErrorReason::SyncCredentialRequired), _) => "errReasonSyncCredentialRequired",
        (Some(ErrorReason::SyncFeatureMissing), _) => "errReasonSyncFeatureMissing",
        (_, ApplicationErrorCode::Unavailable | ApplicationErrorCode::Timeout) => {
            "localServiceDisconnected"
        }
        (_, ApplicationErrorCode::InvalidArgument | ApplicationErrorCode::NotFound) => {
            "localServiceInvalidArgument"
        }
        (_, ApplicationErrorCode::Conflict) => "localServiceConflict",
        _ => "localServiceActionFailed",
    };
    let text = translator.text(key);
    match &error.field {
        Some(field) => format!("{text} ({field})"),
        None => text.to_owned(),
    }
}

/// 空体积 = 不限；接受纯字节或 K/M/G/T 和可选 B 的 1024 进制表示。
/// 整数运算防止浮点精度损失与 i64 溢出。
fn parse_size(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    let number_end = text
        .bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
        .count();
    let (number, unit) = text.split_at(number_end);
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) if !fraction.is_empty() => (whole, fraction),
        Some(_) => return None,
        None => (number, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let multiplier: i128 = match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "K" | "KB" => 1024,
        "M" | "MB" => 1024_i128.pow(2),
        "G" | "GB" => 1024_i128.pow(3),
        "T" | "TB" => 1024_i128.pow(4),
        _ => return None,
    };
    let whole = whole.parse::<i128>().ok()?.checked_mul(multiplier)?;
    let mut fractional = 0_i128;
    let mut denominator = 1_i128;
    for digit in fraction.bytes() {
        fractional = fractional
            .checked_mul(10)?
            .checked_add(i128::from(digit - b'0'))?;
        denominator = denominator.checked_mul(10)?;
    }
    let bytes = whole.checked_add(fractional.checked_mul(multiplier)? / denominator)?;
    i64::try_from(bytes).ok()
}

fn parse_fetch_limit(text: &str) -> Option<i32> {
    text.trim()
        .parse::<i32>()
        .ok()
        .filter(|value| (1..=100).contains(value))
}

fn format_size(bytes: i64) -> String {
    if bytes <= 0 {
        return String::new();
    }
    for (unit, suffix) in [
        (1024_i64.pow(4), "T"),
        (1024_i64.pow(3), "G"),
        (1024_i64.pow(2), "M"),
        (1024, "K"),
    ] {
        if bytes >= unit && bytes % unit == 0 {
            return format!("{}{suffix}", bytes / unit);
        }
    }
    bytes.to_string()
}

#[cfg(test)]
mod tests {
    use super::{format_size, parse_fetch_limit, parse_size};

    #[test]
    fn size_parser_preserves_fractional_bytes_and_rejects_overflow_or_invalid_suffix() {
        assert_eq!(parse_size(" 1.5 GB "), Some(1_610_612_736));
        assert_eq!(parse_size("0.5K"), Some(512));
        assert_eq!(parse_size(""), Some(0));
        assert_eq!(parse_size("-2G"), None);
        assert_eq!(parse_size("1.5.2M"), None);
        assert_eq!(parse_size("2PB"), None);
        assert_eq!(parse_size("9223372036854775808"), None);
        assert_eq!(parse_size("9223372036854775807"), Some(i64::MAX));
    }

    #[test]
    fn fetch_limit_rejects_out_of_range_and_non_integer_values() {
        assert_eq!(parse_fetch_limit(" 1 "), Some(1));
        assert_eq!(parse_fetch_limit("100"), Some(100));
        for invalid in ["0", "101", "1.5", "2147483648", ""] {
            assert_eq!(parse_fetch_limit(invalid), None);
        }
    }

    #[test]
    fn formatted_sizes_round_trip_for_exact_units_and_non_multiple() {
        for size in [0, 123, 200 * 1024 * 1024, 2 * 1024_i64.pow(3), i64::MAX] {
            assert_eq!(parse_size(&format_size(size)), Some(size));
        }
    }
}
