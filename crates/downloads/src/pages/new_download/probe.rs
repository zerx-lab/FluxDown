//! 链接预探测（#402）：链接框里恰好一条 http(s) 链接时，文本稳定后经 `daemon.link.probe`
//! （daemon 只发一次 HEAD，不消耗一次性令牌）提前显示文件名与大小。
//!
//! 未修改的文件名输入框显示当前探测名，但不把它作为覆盖名提交。
//! 失败 / 超时 / 非下载资源一律只显示中性提示，不阻断提交。

use std::{collections::HashMap, time::Duration};

use fluxdown_protocol::{LinkProbeResult, LinkProbeVerdict, PendingCaptureDto};
use gpui::{App, Context, SharedString, Task, Window};

use super::NewDownloadView;
use crate::{
    controller::{DownloadsCommand, DownloadsResult},
    model::new_download::UrlEntry,
};

/// 链接停止变化多久后才发探测（逐键输入时不逐字符发请求）。
const PROBE_DEBOUNCE: Duration = Duration::from_millis(500);
/// 请求发出后的兜底超时（daemon 自身 4s 总超时，这里防止通道异常时一直停在「探测中」）。
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
/// 单个表单内最多缓存的探测结果数；超过则整体清空（只在连续换链接时才会触及）。
const PROBE_CACHE_LIMIT: usize = 32;

/// 探测到（或捕获方提供）的文件信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProbeInfo {
    pub(super) file_name: String,
    /// 0 = 未知。
    pub(super) total_bytes: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum ProbeStatus {
    /// 无探测（或正在防抖等待）：不显示任何提示。
    #[default]
    Idle,
    Probing,
    Found(ProbeInfo),
    Unavailable,
}

/// 当前链接框内容对应的探测动作。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProbePlan {
    /// 不探测：条目数 ≠ 1，或不是 http(s) 链接（magnet / ed2k / thunder / ftp / 种子）。
    None,
    /// 外部捕获已带文件名 / 大小：沿用，不发请求。
    Capture(ProbeInfo),
    /// 探测该链接。
    Probe(String),
}

fn is_http_url(url: &str) -> bool {
    ["http://", "https://"].into_iter().any(|scheme| {
        url.len() >= scheme.len()
            && url.as_bytes()[..scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
    })
}

pub(super) fn probe_plan(entries: &[UrlEntry], captures: &[PendingCaptureDto]) -> ProbePlan {
    let [entry] = entries else {
        return ProbePlan::None;
    };
    if !is_http_url(&entry.url) {
        return ProbePlan::None;
    }
    if let Some(capture) = captures.iter().find(|capture| capture.url == entry.url) {
        let file_name = capture.file_name.trim();
        if !file_name.is_empty() || capture.file_size > 0 {
            return ProbePlan::Capture(ProbeInfo {
                file_name: file_name.to_owned(),
                total_bytes: capture.file_size.max(0),
            });
        }
    }
    ProbePlan::Probe(entry.url.clone())
}

/// daemon 探测结果 → 展示状态：只有确认是下载资源且至少拿到名称或大小才算成功。
fn status_from(result: &LinkProbeResult) -> ProbeStatus {
    if result.verdict != LinkProbeVerdict::Resource {
        return ProbeStatus::Unavailable;
    }
    let file_name = result.file_name.trim();
    let total_bytes = result.total_bytes.max(0);
    if file_name.is_empty() && total_bytes == 0 {
        ProbeStatus::Unavailable
    } else {
        ProbeStatus::Found(ProbeInfo {
            file_name: file_name.to_owned(),
            total_bytes,
        })
    }
}

pub(super) enum RenameEdit {
    Automatic(SharedString),
    Cleared,
    Custom,
}

/// 预探测状态。`generation` 每次目标变化递增，过期的异步结果据此丢弃。
pub(super) struct LinkProbe {
    generation: u64,
    /// 当前探测目标（仅 [`ProbePlan::Probe`]）；同一链接重复刷新不重复探测。
    target: Option<String>,
    status: ProbeStatus,
    /// 链接 → 已完成的探测结果（失败 / 通道错误不缓存，换回该链接会重试）。
    cache: HashMap<String, ProbeStatus>,
    /// 防抖 + 请求任务与超时任务；替换 / 清空即取消。
    tasks: Vec<Task<()>>,
}

impl LinkProbe {
    pub(super) fn new() -> Self {
        Self {
            generation: 0,
            target: None,
            status: ProbeStatus::Idle,
            cache: HashMap::new(),
            tasks: Vec::new(),
        }
    }

    pub(super) fn observed_file_name(&self) -> Option<&str> {
        match &self.status {
            ProbeStatus::Found(info) if !info.file_name.is_empty() => Some(info.file_name.as_str()),
            _ => None,
        }
    }

    pub(super) fn observed_file_name_for(&self, url: &str) -> Option<&str> {
        self.observed_file_name()
            .filter(|_| self.target.as_deref() == Some(url))
    }

    pub(super) fn name_hint_for(&self, url: &str, file_name: &str) -> Option<&str> {
        self.observed_file_name_for(url)
            .filter(|name| *name != file_name)
    }

    /// 作废进行中的探测并切到新状态。
    fn retarget(&mut self, target: Option<String>, status: ProbeStatus) {
        self.generation += 1;
        self.tasks.clear();
        self.target = target;
        self.status = status;
    }

    pub(super) fn invalidate(&mut self) {
        self.cache.clear();
        self.retarget(None, ProbeStatus::Idle);
    }

    /// 链接自带的 `out=`（含浏览器捕获名）优先于探测名；不为批量链接预填名称。
    pub(super) fn file_name<'a>(&'a self, entries: &'a [UrlEntry]) -> &'a str {
        let [entry] = entries else {
            return "";
        };
        if !entry.file_name.is_empty() {
            return &entry.file_name;
        }
        self.observed_file_name().unwrap_or_default()
    }
}

impl NewDownloadView {
    /// 链接 / 捕获变化后同步探测：满足条件才（防抖后）发请求，其余情况清除状态。
    pub(super) fn sync_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.target != super::DispatchTarget::Local && self.has_routed_capture() {
            self.probe.retarget(None, ProbeStatus::Idle);
            self.sync_rename(window, cx);
            return;
        }
        if self.offline {
            // 离线下载由云端取源，不在本机探测（探测请求不带表单的鉴权，也会白耗一次性链接）：
            // 只保留与当前链接对应的已出结果的探测（及捕获自带的信息），其余作废；切回直连时
            // `set_offline` 会按当前链接重新探测。
            match probe_plan(&self.entries, &self.captures) {
                ProbePlan::Capture(info) => {
                    if self.probe.target.is_some()
                        || self.probe.status != ProbeStatus::Found(info.clone())
                    {
                        self.probe.retarget(None, ProbeStatus::Found(info));
                    }
                }
                plan => {
                    let settled = matches!(plan, ProbePlan::Probe(url) if self.probe.target.as_deref() == Some(url.as_str()))
                        && !matches!(self.probe.status, ProbeStatus::Idle | ProbeStatus::Probing);
                    if !settled
                        && (self.probe.target.is_some() || self.probe.status != ProbeStatus::Idle)
                    {
                        self.probe.retarget(None, ProbeStatus::Idle);
                    }
                }
            }
            self.sync_rename(window, cx);
            return;
        }
        match probe_plan(&self.entries, &self.captures) {
            ProbePlan::None => {
                if self.probe.target.is_some() || self.probe.status != ProbeStatus::Idle {
                    self.probe.retarget(None, ProbeStatus::Idle);
                }
            }
            ProbePlan::Capture(info) => {
                if self.probe.target.is_some()
                    || self.probe.status != ProbeStatus::Found(info.clone())
                {
                    self.probe.retarget(None, ProbeStatus::Found(info));
                }
            }
            ProbePlan::Probe(url) => {
                if self.probe.target.as_deref() != Some(url.as_str()) {
                    match self.probe.cache.get(&url).cloned() {
                        Some(cached) => self.probe.retarget(Some(url), cached),
                        None => {
                            self.probe.retarget(Some(url.clone()), ProbeStatus::Idle);
                            self.spawn_probe(url, window, cx);
                        }
                    }
                }
            }
        }
        self.sync_rename(window, cx);
    }

    fn spawn_probe(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.probe.generation;
        let port = self.port.clone();
        let request_url = url.clone();
        let request = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PROBE_DEBOUNCE).await;
            let Ok(current) = this.update_in(cx, |this, _, cx| {
                let current = this.probe.generation == generation;
                if current {
                    this.probe.status = ProbeStatus::Probing;
                    cx.notify();
                }
                current
            }) else {
                // 表单已释放，不再回写。
                return;
            };
            if !current {
                return;
            }
            let outcome = match port
                .execute(DownloadsCommand::ProbeLink {
                    url: request_url.clone(),
                })
                .await
            {
                Ok(DownloadsResult::Value(value)) => {
                    serde_json::from_value::<LinkProbeResult>(value)
                        .ok()
                        .map(|result| status_from(&result))
                }
                _ => None,
            };
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.finish_probe(generation, request_url, outcome, window, cx);
            }) else {
                return;
            };
        });
        let timeout = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(PROBE_DEBOUNCE + PROBE_TIMEOUT)
                .await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if this.probe.generation == generation && this.probe.status == ProbeStatus::Probing
                {
                    this.probe.status = ProbeStatus::Unavailable;
                    this.sync_rename(window, cx);
                    cx.notify();
                }
            }) else {
                return;
            };
        });
        self.probe.tasks = vec![request, timeout];
    }

    /// `outcome` 为 `None` = 请求失败（通道错误 / 响应无法解析）：显示中性提示但不缓存。
    fn finish_probe(
        &mut self,
        generation: u64,
        url: String,
        outcome: Option<ProbeStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.probe.generation != generation {
            return;
        }
        let status = match outcome {
            Some(status) => {
                if self.probe.cache.len() >= PROBE_CACHE_LIMIT {
                    self.probe.cache.clear();
                }
                self.probe.cache.insert(url, status.clone());
                status
            }
            None => ProbeStatus::Unavailable,
        };
        self.probe.status = status;
        self.sync_rename(window, cx);
        cx.notify();
    }

    pub(super) fn rename_value(&self, cx: &App) -> String {
        if matches!(self.rename_edit, RenameEdit::Custom) {
            return self.manual_rename(cx);
        }
        self.single_capture()
            .and_then(|capture| self.capture_names.get(&capture.transaction_id))
            .map_or_else(String::new, ToString::to_string)
    }

    pub(super) fn manual_rename(&self, cx: &App) -> String {
        if self.entries.len() == 1 && matches!(self.rename_edit, RenameEdit::Custom) {
            self.rename.read(cx).value().trim().to_owned()
        } else {
            String::new()
        }
    }

    pub(super) fn is_current_capture(&self, transaction_id: &str) -> bool {
        self.single_capture()
            .is_some_and(|capture| capture.transaction_id == transaction_id)
    }

    pub(super) fn rename_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.rename.read(cx).value();
        let text = value.trim();
        if text.is_empty()
            || !matches!(&self.rename_edit, RenameEdit::Automatic(name) if text == name.trim())
        {
            if !self.capture_names.is_empty()
                && let Some(capture) = self.single_capture()
                && self.capture_names.contains_key(&capture.transaction_id)
            {
                let id = capture.transaction_id.clone();
                self.capture_names.remove(&id);
            }
            // Leave an empty field alone while the user is typing a replacement.
            self.rename_edit = if text.is_empty() {
                RenameEdit::Cleared
            } else {
                RenameEdit::Custom
            };
        }
        self.sync_category(window, cx);
        self.sync_duplicate_hint(window, cx);
        cx.notify();
    }

    pub(super) fn rename_blurred(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.rename_edit, RenameEdit::Cleared) {
            self.rename_edit = RenameEdit::Automatic(SharedString::default());
            self.sync_rename(window, cx);
        }
    }

    /// Refresh the editable suggestion without overwriting manual input.
    pub(super) fn sync_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let RenameEdit::Automatic(previous) = &self.rename_edit {
            let detected = self
                .single_capture()
                .and_then(|capture| self.capture_names.get(&capture.transaction_id))
                .map_or_else(|| self.probe.file_name(&self.entries), SharedString::as_str);
            if detected != previous.as_str() {
                let name = SharedString::from(detected);
                self.rename_edit = RenameEdit::Automatic(name.clone());
                self.rename
                    .update(cx, |input, cx| input.set_value(name, window, cx));
            }
        }
        self.sync_category(window, cx);
        self.sync_duplicate_hint(window, cx);
    }

    /// 文件卡片的说明行：探测中（带转圈）/ 大小（0 = 未知）/ 无法获取；无探测时为 `None`。
    pub(super) fn probe_caption(&self) -> Option<(SharedString, bool)> {
        match &self.probe.status {
            ProbeStatus::Idle => None,
            ProbeStatus::Probing => Some((self.strings.probe_checking.clone(), true)),
            ProbeStatus::Found(info) => {
                Some((self.strings.format_probe_size(info.total_bytes), false))
            }
            ProbeStatus::Unavailable => Some((self.strings.probe_unavailable.clone(), false)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        future::ready,
        rc::Rc,
        sync::Arc,
    };

    use fluxdown_protocol::{
        ApplicationErrorCode, CaptureResolveParams, CategoryRouteDto, CategoryRuleDto,
        LinkProbeResult, LinkProbeVerdict, PendingCaptureDto, ResolvePreviewResponse, RpcErrorData,
    };
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{
        App, AppContext as _, Context, EntityInputHandler as _, TestApp, TestAppWindow, Window,
    };
    use gpui_component::input::{InputEvent, Position};

    use super::{NewDownloadView, ProbeInfo, ProbePlan, ProbeStatus, probe_plan, status_from};
    use crate::{
        controller::{DownloadsCommand, DownloadsPort, DownloadsResult, PortFuture},
        model::new_download::{UrlEntry, build_requests},
        submission::{NewDownloadSubmission, SubmissionHooks, run_submission},
    };

    fn entry(url: &str) -> UrlEntry {
        UrlEntry {
            url: url.to_owned(),
            ..UrlEntry::default()
        }
    }

    fn capture(url: &str, file_name: &str, file_size: i64) -> PendingCaptureDto {
        PendingCaptureDto {
            transaction_id: "t".to_owned(),
            url: url.to_owned(),
            file_name: file_name.to_owned(),
            created_at_unix_ms: 0,
            name_hints: None,
            file_size,
            referrer: String::new(),
            save_dir: String::new(),
            save_dir_explicit: false,
            has_cookies: false,
            header_names: Vec::new(),
            suggested_target: None,
            routing_error: None,
            plain_get: false,
        }
    }

    const URL: &str = "https://example.com/download.zip";

    struct NoManifest;

    impl DownloadsPort for NoManifest {
        fn execute(&self, command: DownloadsCommand) -> PortFuture<DownloadsResult> {
            Box::pin(async move {
                match command {
                    DownloadsCommand::ResolvePreview { request, .. } => {
                        Ok(DownloadsResult::Preview(Box::new(ResolvePreviewResponse {
                            name: String::new(),
                            source_url: request.url,
                            error: String::new(),
                            plugin_id: String::new(),
                            items: Vec::new(),
                            archive_metadata: None,
                        })))
                    }
                    _ => Err(RpcErrorData::new(ApplicationErrorCode::Internal, false)),
                }
            })
        }
    }

    fn assert_name(view: &NewDownloadView, cx: &App, visible: &str, submitted: &str) {
        assert_eq!(&*view.rename.read(cx).value(), visible);
        let built = build_requests(&view.entries, &view.draft_options(false, None, cx));
        let item = built.items.first().expect("single download request");
        assert_eq!(item.request.file_name, submitted);
    }

    fn apply_probe(
        view: &mut NewDownloadView,
        name: &str,
        window: &mut Window,
        cx: &mut Context<NewDownloadView>,
    ) {
        let url = view.entries[0].url.clone();
        view.probe.retarget(Some(url.clone()), ProbeStatus::Probing);
        view.finish_probe(
            view.probe.generation,
            url,
            Some(ProbeStatus::Found(ProbeInfo {
                file_name: name.to_owned(),
                total_bytes: 100,
            })),
            window,
            cx,
        );
    }

    fn with_download_view(check: impl FnOnce(&mut TestAppWindow<NewDownloadView>, &mut TestApp)) {
        let port = Arc::new(NoManifest);
        let mut app = TestApp::new();
        let translator = app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            let catalog = I18nCatalog::load_embedded().expect("catalog");
            cx.new(|_| catalog.translator("en"))
        });
        let mut win = app.open_window(|window, cx| {
            NewDownloadView::new(
                translator,
                Default::default(),
                port,
                Rc::new(|_, _, _| {}),
                |_| None,
                window,
                cx,
            )
        });
        check(&mut win, &mut app);
    }

    #[test]
    fn inferred_capture_target_does_not_leak_to_replacement_links() {
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                let target = super::super::DeviceEntry {
                    id: "phone".to_owned(),
                    kind: super::super::DeviceKind::Cloud,
                    link_fingerprint: None,
                    link_online: None,
                    label: "Phone".to_owned(),
                    online: Some(true),
                    default_save_dir: None,
                    path_style: None,
                };
                view.context.save_dir = "/downloads".to_owned();
                view.save_dir
                    .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                view.set_targets(vec![target], window, cx);
                let mut pending = capture(URL, "", 0);
                pending.suggested_target = Some("cloud:phone".to_owned());
                view.add_captures(vec![pending], window, cx);
                assert_eq!(
                    view.target,
                    super::super::DispatchTarget::Cloud("phone".to_owned())
                );
                assert!(view.draft_preflight_params(cx).is_none());
                view.set_targets(Vec::new(), window, cx);
                assert!(
                    !view.can_submit(cx),
                    "a missing inferred device must not become a local submission"
                );
                assert!(view.draft_preflight_params(cx).is_none());
                view.urls.update(cx, |input, cx| {
                    input.set_value("https://example.com/another.zip", window, cx)
                });
                view.refresh_entries(window, cx);
                assert_eq!(view.target, super::super::DispatchTarget::Local);
                assert!(view.inferred_capture_target.is_none());
                assert_eq!(
                    view.draft_preflight_params(cx).unwrap().url,
                    "https://example.com/another.zip"
                );
            });
        });
    }

    #[test]
    fn capture_preflight_uses_the_final_directory_when_intake_routing_is_disabled() {
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.context.save_dir = "/downloads".to_owned();
                view.context.category_route = Some(CategoryRouteDto {
                    rules: vec![CategoryRuleDto {
                        match_mode: "extension".to_owned(),
                        extensions: vec!["zip".to_owned()],
                        save_dir: "/downloads/archives".to_owned(),
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                let mut pending = capture(URL, "archive.zip", 0);
                pending.save_dir = "/downloads/archives".to_owned();
                view.add_captures(vec![pending], window, cx);
                let automatic = view.draft_preflight_params(cx).unwrap();
                assert_eq!(automatic.url, URL);
                assert!(automatic.file_name.is_empty());
            });

            edit_name(win, "archive.pdf");
            win.update(|view, window, cx| {
                let renamed = view.draft_preflight_params(cx).unwrap();
                assert_eq!(renamed.file_name, "archive.pdf");
                assert_eq!(renamed.name_hint, "archive.zip");
                assert_eq!(renamed.save_dir, "/downloads");
                assert!(renamed.category_route.is_none());

                view.category_dir_manually_edited = true;
                view.save_dir.update(cx, |input, cx| {
                    input.set_value("/downloads/archives", window, cx)
                });
                let manual = view.draft_preflight_params(cx).unwrap();
                assert_eq!(manual.save_dir, "/downloads/archives");
                assert!(manual.category_route.is_none());
            });
        });
    }

    #[test]
    fn recording_category_follows_the_finished_file_name() {
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.context.save_dir = "/downloads".to_owned();
                view.context.category_route = Some(CategoryRouteDto {
                    rules: vec![
                        CategoryRuleDto {
                            match_mode: "regex".to_owned(),
                            regex_pattern: r"^live\.flv$".to_owned(),
                            save_dir: "/default-live".to_owned(),
                            ..Default::default()
                        },
                        CategoryRuleDto {
                            match_mode: "regex".to_owned(),
                            regex_pattern: r"^节目\.zip\.flv$".to_owned(),
                            save_dir: "/shows".to_owned(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                });
                view.set_recording_form(true, window, cx);
                view.recording_url
                    .as_ref()
                    .unwrap()
                    .update(cx, |input, cx| {
                        input.replace_all("https://example.test/stream", window, cx);
                    });
            });
            for (rename, expected) in [
                ("", "/default-live"),
                (" 节目.zip ", "/shows"),
                ("节目.zip.FLV", "/shows"),
                (" ", "/default-live"),
            ] {
                edit_name(win, rename);
                win.update(|view, _, cx| {
                    assert_eq!(&*view.save_dir.read(cx).value(), expected);
                });
            }
        });
    }

    #[test]
    fn recording_editor_never_probes_or_expands_and_submits_one_literal_get() {
        struct NoRequests;
        impl DownloadsPort for NoRequests {
            fn execute(&self, _: DownloadsCommand) -> PortFuture<DownloadsResult> {
                panic!("recording input must not trigger a host request")
            }
        }

        for later in [false, true] {
            with_download_view(|win, app| {
                let submitted = Rc::new(RefCell::new(None));
                win.update(|view, window, cx| {
                    view.port = Arc::new(NoRequests);
                    view.save_dir
                        .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                    view.context.manual_proxy_url = "http://proxy.test:8080".into();
                    view.proxy_choice = crate::model::new_download::ProxyChoice::GlobalManual;
                    view.set_recording_form(true, window, cx);
                    let submitted = submitted.clone();
                    view.on_submit = Rc::new(move |submission, _, _| {
                        assert!(submitted.replace(Some(submission)).is_none());
                    });
                });
                for invalid in [
                    "rtmp://example.test/live",
                    "https:///no-host",
                    "https://[bad",
                    "https://[not-ipv6]/live",
                    "http://example.test:99999/live",
                    "http://example.test:port/live",
                    "https://example.test\\live",
                    "https://a.test\nhttps://a.test",
                    "https://a.test\n out=other.flv",
                    "aria2c https://a.test",
                ] {
                    win.update(|view, window, cx| {
                        view.recording_url
                            .as_ref()
                            .unwrap()
                            .update(cx, |input, cx| {
                                input.replace_all(invalid, window, cx);
                            });
                    });
                    win.update(|view, window, cx| {
                        assert!(!view.can_submit(cx));
                        view.submit(later, None, window, cx);
                        assert!(submitted.borrow().is_none());
                        let draft = view.recording_url.as_ref().unwrap().read(cx).value();
                        assert_eq!(&*draft, invalid);
                    });
                }
                let live = if later {
                    "http://example.test:65535/live[1-3]?sig=a%20b&token=2"
                } else {
                    "https://[::1]:8443/live[1-3]?sig=a%20b&token=2"
                };
                win.update(|view, window, cx| {
                    view.recording_url
                        .as_ref()
                        .unwrap()
                        .update(cx, |input, cx| {
                            input.replace_all(live, window, cx);
                        });
                });
                app.run_until_parked();
                win.update(|view, window, cx| {
                    view.set_recording_form(false, window, cx);
                    assert!(view.is_recording_form());
                    assert_eq!(view.probe.target, None);
                    assert!(view.draft_preflight_params(cx).is_none());
                    assert!(view.can_submit(cx));
                    view.push_header_row("X-Range", "allowed", window, cx);
                    let key = view.headers.last().unwrap().key.clone();
                    for blocked in [" rAnGe ", "IF-Range"] {
                        key.update(cx, |input, cx| input.set_value(blocked, window, cx));
                        assert!(!view.can_submit(cx));
                        view.submit(later, None, window, cx);
                        assert!(submitted.borrow().is_none());
                    }
                    key.update(cx, |input, cx| input.set_value("X-Range", window, cx));
                    assert!(view.can_submit(cx));
                    view.submit(later, Some("stream-queue".into()), window, cx);
                });
                app.run_until_parked();
                let submission = submitted.take().expect("explicit recording submission");
                assert_eq!(submission.starts_immediately(), !later);
                let NewDownloadSubmission::RecordFlv { request, .. } = submission else {
                    panic!("unexpected ordinary or batch submission");
                };
                assert_eq!(request.url, live);
                assert_eq!(request.queue_id, "stream-queue");
                assert_eq!(request.proxy_url, "http://proxy.test:8080");
                assert_eq!(request.save_dir, "/downloads");
                assert_eq!(request.start_paused, later);
                assert!(
                    request.method.is_none()
                        && request.body.is_none()
                        && request.audio_url.is_none()
                );
            });
        }
    }

    #[test]
    fn recording_cannot_be_selected_over_an_existing_link_or_capture() {
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.append_urls(
                    vec!["https://example.test/movie.flv#recordFlv".into()],
                    window,
                    cx,
                );
                view.set_recording_form(true, window, cx);
                assert!(!view.is_recording_form());
                assert_eq!(
                    view.probe.target.as_deref(),
                    Some("https://example.test/movie.flv#recordFlv")
                );
            });
        });
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.add_captures(vec![capture(URL, "name", 1)], window, cx);
                view.urls
                    .update(cx, |input, cx| input.set_value("", window, cx));
                view.refresh_entries(window, cx);
                view.set_recording_form(true, window, cx);
                assert!(!view.is_recording_form());
            });
        });
    }

    #[test]
    fn offline_mode_never_probes_and_direct_mode_resumes() {
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.entries = vec![entry(URL)];
                view.offline = true;
                view.sync_probe(window, cx);
                assert_eq!(view.probe.target, None);
                assert_eq!(view.probe.status, ProbeStatus::Idle);

                view.offline = false;
                view.sync_probe(window, cx);
                assert_eq!(view.probe.target.as_deref(), Some(URL));

                // 探测排队中切到离线：作废它，不留过期结果。
                view.offline = true;
                view.sync_probe(window, cx);
                assert_eq!(view.probe.target, None);
            });
        });
    }

    #[test]
    fn probe_preserves_a_manual_draft_matching_the_detected_name() {
        with_download_view(|win, _| {
            const DRAFT: &str = "报告  版本.7z.001";
            win.update(|view, _, _| view.entries = vec![entry(URL)]);
            edit_name(win, DRAFT);
            win.update(|view, window, cx| {
                apply_probe(view, DRAFT, window, cx);
                assert_name(view, cx, DRAFT, DRAFT);
                apply_probe(view, "Server.zip", window, cx);
                assert_name(view, cx, DRAFT, DRAFT);
            });
        });
    }

    #[test]
    fn probe_preserves_a_padded_prefill_on_same_url_refresh() {
        const NAME: &str = "Detected.zip";
        const PADDED: &str = "  Detected.zip  ";

        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.entries = vec![entry(URL)];
                apply_probe(view, NAME, window, cx);
                assert_name(view, cx, NAME, "");
            });
            edit_name(win, PADDED);
            win.update(|view, window, cx| {
                view.urls.update(cx, |input, cx| {
                    input.set_value(format!("{URL}\n\n"), window, cx)
                });
                view.refresh_entries(window, cx);
                assert_name(view, cx, PADDED, "");
            });
        });
    }

    #[test]
    fn clearing_a_custom_name_restores_automatic_naming() {
        const DRAFT: &str = "  My  file.zip  ";
        const SUGGESTION: &str = "وثيقة.pdf";

        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.context.category_route = Some(CategoryRouteDto {
                    rules: vec![CategoryRuleDto {
                        match_mode: "extension".to_owned(),
                        extensions: vec!["pdf".to_owned()],
                        save_dir: "/downloads/documents".to_owned(),
                        ..Default::default()
                    }],
                    other_dir: "/downloads/other".to_owned(),
                    ..Default::default()
                });
                view.entries = vec![entry(URL)];
                apply_probe(view, "Detected.zip", window, cx);
                assert_name(view, cx, "Detected.zip", "");
            });
            edit_name(win, DRAFT);
            win.update(|view, window, cx| {
                apply_probe(view, "Server.pdf", window, cx);
                assert_name(view, cx, DRAFT, "My  file.zip");
                assert_eq!(&*view.save_dir.read(cx).value(), "/downloads/other");
            });

            edit_name(win, "");
            win.update(|view, window, cx| {
                apply_probe(view, SUGGESTION, window, cx);
                assert_name(view, cx, "", "");
                assert_eq!(&*view.save_dir.read(cx).value(), "/downloads/documents");
            });
            edit_name(win, DRAFT);
            win.update(|view, _, cx| assert_name(view, cx, DRAFT, "My  file.zip"));

            edit_name(win, "  ");
            win.update(|view, _, cx| {
                assert_name(view, cx, "  ", "");
                view.rename.update(cx, |_, cx| cx.emit(InputEvent::Blur));
            });
            win.update(|view, _, cx| assert_name(view, cx, SUGGESTION, ""));
        });
    }

    #[test]
    fn per_entry_names_survive_a_single_to_batch_transition() {
        const ENTRY_NAME: &str = "表示名.tar.gz";
        with_download_view(|win, _| {
            win.update(|view, window, cx| {
                view.entries = vec![UrlEntry {
                    file_name: ENTRY_NAME.to_owned(),
                    ..entry(URL)
                }];
                apply_probe(view, "Server.zip", window, cx);
                assert_name(view, cx, ENTRY_NAME, ENTRY_NAME);
            });
            edit_name(win, "Single override.zip");
            win.update(|view, window, cx| {
                assert_name(view, cx, "Single override.zip", "Single override.zip");
                view.entries.push(UrlEntry {
                    file_name: "Second.zip".to_owned(),
                    ..entry("https://example.com/second")
                });
                view.sync_probe(window, cx);
                let built = build_requests(&view.entries, &view.draft_options(false, None, cx));
                let names: Vec<_> = built
                    .items
                    .iter()
                    .map(|item| item.request.file_name.as_str())
                    .collect();
                assert_eq!(names, [ENTRY_NAME, "Second.zip"]);
            });
        });
    }

    fn edit_name(win: &mut TestAppWindow<NewDownloadView>, text: &str) {
        win.update(|view, window, cx| {
            view.rename.update(cx, |input, cx| {
                input.replace_all(text.to_owned(), window, cx)
            });
        });
    }

    #[test]
    fn capture_suggestions_expire_without_clearing_manual_renames() {
        const CHOSEN: &str = "From the page title.zip";
        const TYPED: &str = "My manual name.pdf";
        for same_url in [true, false] {
            for manual in [true, false] {
                with_download_view(|win, _| {
                    let mut replacement = capture(URL, "replacement.pdf", 0);
                    replacement.transaction_id = "replacement".to_owned();
                    win.update(|view, window, cx| {
                        view.add_captures(
                            vec![capture(URL, "download.zip", 0), replacement.clone()],
                            window,
                            cx,
                        );
                        view.choose_capture_name("t".into(), CHOSEN.into(), window, cx);
                        view.refresh_entries(window, cx);
                        assert_eq!(&*view.rename.read(cx).value(), CHOSEN);
                        assert_eq!(view.rename_value(cx), CHOSEN);
                    });
                    if manual {
                        edit_name(win, TYPED);
                    }
                    win.update(|view, window, cx| {
                        if same_url {
                            // A different capture can replace the original even for the same URL.
                            view.retain_captures(&[replacement], window, cx);
                        } else {
                            view.urls.update(cx, |input, cx| {
                                input.replace_all("https://example.net/unrelated", window, cx);
                            });
                        }
                    });
                    win.update(|view, _, cx| {
                        if manual {
                            assert_name(view, cx, TYPED, TYPED);
                        } else {
                            let automatic = if same_url { "replacement.pdf" } else { "" };
                            assert_name(view, cx, automatic, automatic);
                        }
                    });
                });
            }
        }
    }

    #[test]
    fn capture_confirmation_preserves_explicit_out_matching_the_generated_name() {
        const NAME: &str = "公告.pdf";
        #[derive(Clone, Copy)]
        enum Edit {
            Unrelated,
            QueuedComments,
            ImeComment,
            CanceledImeComment,
            ImeCommittedIdentically,
            ImeRestoredOnCancel { was_explicit: bool },
            TypedBeforeCapture,
            ReplacedIdentically,
            AppendedIdentically,
            Chosen,
            Cleared,
            OriginalCaptureExpires,
        }
        for (edit, expected) in [
            (Edit::Unrelated, ("t", false, "")),
            (Edit::QueuedComments, ("t", false, "")),
            (Edit::ImeComment, ("t", false, "")),
            (Edit::CanceledImeComment, ("t", false, "")),
            (Edit::ImeCommittedIdentically, ("t", true, NAME)),
            (
                Edit::ImeRestoredOnCancel {
                    was_explicit: false,
                },
                ("t", false, ""),
            ),
            (
                Edit::ImeRestoredOnCancel { was_explicit: true },
                ("t", true, NAME),
            ),
            (Edit::TypedBeforeCapture, ("t", true, NAME)),
            (Edit::ReplacedIdentically, ("t", true, NAME)),
            (Edit::AppendedIdentically, ("t", true, NAME)),
            (Edit::Chosen, ("t", true, NAME)),
            (Edit::Cleared, ("t", false, "")),
            (Edit::OriginalCaptureExpires, ("later", false, "")),
        ] {
            with_download_view(|win, app| {
                let text = format!("{URL}\n  out={NAME}");
                if matches!(
                    edit,
                    Edit::TypedBeforeCapture | Edit::ImeRestoredOnCancel { was_explicit: true }
                ) {
                    win.update(|view, window, cx| {
                        view.urls.update(cx, |input, cx| {
                            input.replace_all(text.clone(), window, cx);
                        });
                    });
                }
                let confirmations = win.update(|view, window, cx| {
                    let mut later = capture(URL, "later.pdf", 0);
                    later.transaction_id = "later".to_owned();
                    view.add_captures(vec![capture(URL, NAME, 0), later.clone()], window, cx);
                    if matches!(edit, Edit::OriginalCaptureExpires) {
                        view.retain_captures(&[later], window, cx);
                    }
                    view.save_dir
                        .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                    record_capture_resolutions(view)
                });
                win.update(|view, window, cx| match edit {
                    Edit::Unrelated => view.urls.update(cx, |input, cx| {
                        input.insert("# note: ✓\n", window, cx);
                    }),
                    Edit::QueuedComments => view.urls.update(cx, |input, cx| {
                        input.insert("# first\n", window, cx);
                        input.insert("# second: ✓\n", window, cx);
                    }),
                    Edit::ImeComment => view.urls.update(cx, |input, cx| {
                        input.set_cursor_position(Position::new(1, u32::MAX), window, cx);
                        input.insert("\n# ", window, cx);
                        input.replace_and_mark_text_in_range(None, "n", Some(1..1), window, cx);
                        input.replace_text_in_range(None, "你", window, cx);
                    }),
                    Edit::CanceledImeComment => view.urls.update(cx, |input, cx| {
                        input.insert("# before\n", window, cx);
                        input.set_cursor_position(Position::new(2, u32::MAX), window, cx);
                        input.insert("\n# after ", window, cx);
                        input.set_cursor_position(Position::new(0, u32::MAX), window, cx);
                        input.replace_and_mark_text_in_range(None, "n", None, window, cx);
                        input.replace_and_mark_text_in_range(None, "", None, window, cx);
                        input.set_cursor_position(Position::new(3, u32::MAX), window, cx);
                        input.replace_and_mark_text_in_range(None, "n", None, window, cx);
                        input.replace_text_in_range(None, "你", window, cx);
                    }),
                    Edit::ImeCommittedIdentically | Edit::ImeRestoredOnCancel { .. } => {
                        view.urls.update(cx, |input, cx| {
                            let start = URL.len() + "\n  out=".len();
                            input.set_selected_range(start..start + "公告".len(), cx);
                            input.replace_and_mark_text_in_range(None, "gonggao", None, window, cx);
                            if matches!(edit, Edit::ImeRestoredOnCancel { .. }) {
                                input
                                    .replace_and_mark_text_in_range(None, "公告", None, window, cx);
                                input.unmark_text(window, cx);
                            } else {
                                input.replace_text_in_range(None, "公告", window, cx);
                            }
                        })
                    }
                    Edit::ReplacedIdentically => view.urls.update(cx, |input, cx| {
                        input.replace_all(text, window, cx);
                    }),
                    Edit::AppendedIdentically => view.urls.update(cx, |input, cx| {
                        input.set_cursor_position(Position::new(1, u32::MAX), window, cx);
                        input.insert(format!("\n  out={NAME}"), window, cx);
                    }),
                    Edit::Chosen | Edit::Cleared => {
                        view.choose_capture_name("t".into(), NAME.into(), window, cx)
                    }
                    _ => {}
                });
                if matches!(edit, Edit::Cleared) {
                    edit_name(win, "  ");
                }
                win.update(|view, window, cx| view.submit(false, None, window, cx));
                app.run_until_parked();
                let confirmations = confirmations.borrow();
                let [resolved] = confirmations.as_slice() else {
                    panic!("expected one capture confirmation");
                };
                assert!(resolved.accepted);
                assert_eq!(
                    (
                        resolved.transaction_id.as_str(),
                        resolved.file_name_explicit,
                        resolved
                            .request
                            .as_ref()
                            .expect("confirmed request")
                            .file_name
                            .as_str(),
                    ),
                    expected,
                );
            });
        }
    }

    fn record_capture_resolutions(
        view: &mut NewDownloadView,
    ) -> Rc<RefCell<Vec<CaptureResolveParams>>> {
        let confirmations = Rc::new(RefCell::new(Vec::new()));
        let sent = confirmations.clone();
        view.on_submit = Rc::new(move |submission, _, cx| {
            let sent = sent.clone();
            cx.spawn(async move |_| {
                let report = run_submission(
                    submission,
                    |command| {
                        if let DownloadsCommand::CaptureResolve(params, _) = command {
                            sent.borrow_mut().push(*params);
                        }
                        Box::pin(ready(Ok(DownloadsResult::Unit)))
                    },
                    SubmissionHooks::new(|_| ready(())),
                )
                .await;
                assert!(!report.failed());
            })
            .detach();
        });
        confirmations
    }

    #[test]
    fn preview_does_not_resubmit_a_resolved_capture_regardless_of_name_intent() {
        const NAME: &str = "Invoice.pdf";
        for (explicit_out, chosen_name) in [(false, false), (false, true), (true, false)] {
            with_download_view(|win, app| {
                let submitted = Rc::new(Cell::new(false));
                win.update(|view, window, cx| {
                    if explicit_out {
                        view.urls.update(cx, |input, cx| {
                            input.set_value(format!("{URL}\n  out={NAME}"), window, cx);
                        });
                    }
                    view.add_captures(vec![capture(URL, NAME, 0)], window, cx);
                    if chosen_name {
                        view.choose_capture_name("t".into(), "Chosen title.pdf".into(), window, cx);
                    }
                    view.save_dir
                        .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                    let submitted = submitted.clone();
                    view.on_submit = Rc::new(move |_, _, _| submitted.set(true));
                    view.submit(false, None, window, cx);
                    view.retain_captures(&[], window, cx);
                });
                app.run_until_parked();
                assert!(!submitted.get());
            });
        }
    }

    #[test]
    fn batch_capture_confirmation_keeps_a_chosen_name_on_its_transaction() {
        const CHOSEN: &str = "From the page title.zip";
        with_download_view(|win, app| {
            let confirmations = win.update(|view, window, cx| {
                view.add_captures(vec![capture(URL, "First.zip", 0)], window, cx);
                view.choose_capture_name("t".into(), CHOSEN.into(), window, cx);
                let mut second = capture("https://example.com/second", "Second.pdf", 0);
                second.transaction_id = "second".to_owned();
                view.add_captures(vec![second], window, cx);
                view.save_dir
                    .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                let confirmations = record_capture_resolutions(view);
                view.submit(false, None, window, cx);
                confirmations
            });
            app.run_until_parked();
            let confirmations = confirmations.borrow();
            let [first, second] = confirmations.as_slice() else {
                panic!("expected both captures to be confirmed");
            };
            assert_eq!(first.transaction_id, "t");
            assert!(first.file_name_explicit);
            assert_eq!(
                first.request.as_ref().expect("first download").file_name,
                CHOSEN,
            );
            assert_eq!(second.transaction_id, "second");
            assert!(!second.file_name_explicit);
            assert_eq!(
                second.request.as_ref().expect("second download").file_name,
                "Second.pdf",
            );
        });
    }

    #[test]
    fn ordinary_probe_name_hint_matches_the_submission_queue_user_agent() {
        use fluxdown_protocol::{LATER_QUEUE_ID, MAIN_QUEUE_ID};

        use super::super::NewDownloadQueue;

        for (later, queue_override, queue_id, expected_hint) in [
            (false, None, "custom", None),
            (true, None, LATER_QUEUE_ID, None),
            (
                false,
                Some(MAIN_QUEUE_ID),
                MAIN_QUEUE_ID,
                Some("Detected.zip"),
            ),
            (
                false,
                Some("inheriting"),
                "inheriting",
                Some("Detected.zip"),
            ),
        ] {
            with_download_view(|win, app| {
                let submitted = Rc::new(RefCell::new(None));
                win.update(|view, window, cx| {
                    view.context.queue_id = "custom".to_owned();
                    view.context.global_user_agent = "ZIP client".to_owned();
                    view.context.queues = [
                        (MAIN_QUEUE_ID, "ZIP client"),
                        (LATER_QUEUE_ID, "PDF client"),
                        ("custom", "PDF client"),
                        ("inheriting", ""),
                    ]
                    .map(|(id, ua)| NewDownloadQueue {
                        id: id.to_owned(),
                        name: id.to_owned(),
                        default_user_agent: ua.to_owned(),
                    })
                    .into();
                    view.entries = vec![entry(URL)];
                    view.auth_autofill.target = Some(URL.to_owned());
                    view.auth_autofill.has_saved_credential = Some(false);
                    view.save_dir
                        .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                    apply_probe(view, "Detected.zip", window, cx);
                    let submitted = submitted.clone();
                    view.on_submit = Rc::new(move |submission, _, _| {
                        let NewDownloadSubmission::Tasks {
                            common, mut items, ..
                        } = submission
                        else {
                            panic!("expected a task");
                        };
                        let item = items.pop().expect("ordinary task");
                        *submitted.borrow_mut() =
                            Some((common.queue_id, item.file_name, item.name_hint));
                    });
                });
                edit_name(win, "Report");
                win.update(|view, window, cx| {
                    view.submit(later, queue_override.map(str::to_owned), window, cx);
                });
                app.run_until_parked();
                let (queue, name, hint) = submitted.take().expect("submitted download");
                assert_eq!(queue, queue_id);
                assert_eq!(name, "Report");
                assert_eq!(hint.as_deref(), expected_hint);
            });
        }
    }

    #[test]
    fn connected_probe_settings_changes_drop_stale_name_evidence() {
        use fluxdown_protocol::{AgentSnapshot, MAIN_QUEUE_ID};

        for (global_change, preview_pending) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            with_download_view(|win, app| {
                let submitted = Rc::new(RefCell::new(None));
                let mut snapshot = AgentSnapshot {
                    daemon_connected: true,
                    ..AgentSnapshot::default()
                };
                snapshot.daemon.queues.push(
                    serde_json::from_value(serde_json::json!({
                        "queueId": MAIN_QUEUE_ID, "name": "Main", "speedLimitKbps": 0,
                        "maxConcurrent": 0, "defaultSaveDir": "", "position": 0,
                        "defaultSegments": 0, "defaultUserAgent": "",
                    }))
                    .expect("main queue"),
                );
                snapshot
                    .daemon
                    .config
                    .values
                    .insert("global_user_agent".to_owned(), "ZIP client".to_owned());
                win.update(|view, window, cx| {
                    view.context.queue_id = MAIN_QUEUE_ID.to_owned();
                    view.refresh_probe_settings(&snapshot, window, cx);
                    view.entries = vec![entry(URL)];
                    view.auth_autofill.target = Some(URL.to_owned());
                    view.auth_autofill.has_saved_credential = Some(false);
                    view.save_dir
                        .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                    apply_probe(view, "Detected.zip", window, cx);
                    let submitted = submitted.clone();
                    view.on_submit = Rc::new(move |submission, _, _| {
                        let NewDownloadSubmission::Tasks { mut items, .. } = submission else {
                            panic!("expected a task");
                        };
                        let item = items.pop().expect("ordinary task");
                        *submitted.borrow_mut() = Some((item.file_name, item.name_hint));
                    });
                });
                edit_name(win, "Report");
                win.update(|view, window, cx| {
                    assert_eq!(
                        view.ordinary_name_hint(URL, "Report", MAIN_QUEUE_ID, cx),
                        Some("Detected.zip")
                    );
                    if preview_pending {
                        view.submit(false, None, window, cx);
                        assert!(view.preview_gate.is_active());
                        assert!(submitted.borrow().is_none());
                    }
                    if global_change {
                        snapshot
                            .daemon
                            .config
                            .values
                            .insert("global_user_agent".to_owned(), "PDF client".to_owned());
                    } else {
                        snapshot.daemon.queues[0].default_user_agent = "PDF client".to_owned();
                    }
                    view.refresh_probe_settings(&snapshot, window, cx);
                    if !preview_pending {
                        view.submit(false, None, window, cx);
                    }
                });
                app.run_until_parked();
                assert_eq!(submitted.take(), Some(("Report".to_owned(), None)));
            });
        }
    }

    #[test]
    fn remote_capture_dispatch_distinguishes_browser_prefills_from_explicit_names() {
        use crate::model::devices::{DeviceEntry, DeviceKind};

        const BROWSER: &str = "Browser title.pdf";
        const EXPLICIT: &str = "Explicit title.pdf";
        for (explicit_out, chosen_name, manual_rename, replaced, expected, hint) in [
            (false, false, false, false, BROWSER, true),
            (true, false, false, false, BROWSER, false),
            (false, true, false, false, EXPLICIT, false),
            (false, false, true, false, EXPLICIT, false),
            (false, false, false, true, "Replacement.pdf", true),
            (true, false, false, true, BROWSER, false),
        ] {
            with_download_view(|win, _| {
                let submitted = Rc::new(RefCell::new(None));
                win.update(|view, window, cx| {
                    if explicit_out {
                        view.urls.update(cx, |input, cx| {
                            input.set_value(format!("{URL}\n  out={BROWSER}"), window, cx);
                        });
                    }
                    view.add_captures(vec![capture(URL, BROWSER, 0)], window, cx);
                    if replaced {
                        let mut next = capture(URL, "Replacement.pdf", 0);
                        next.transaction_id = "next".to_owned();
                        view.reconcile_captures(&[next.clone()], vec![next], window, cx);
                    }
                    if chosen_name {
                        view.choose_capture_name("t".into(), EXPLICIT.into(), window, cx);
                    }
                    let submitted = submitted.clone();
                    view.on_submit = Rc::new(move |submission, _, _| {
                        let NewDownloadSubmission::Remote(mut batch) = submission else {
                            panic!("expected a remote submission");
                        };
                        let item = batch.items.pop().expect("remote task");
                        *submitted.borrow_mut() = Some((item.file_name, item.name_is_hint));
                    });
                });
                if manual_rename {
                    edit_name(win, EXPLICIT);
                }
                win.update(|view, window, cx| {
                    let device = DeviceEntry {
                        id: "remote".to_owned(),
                        kind: DeviceKind::Cloud,
                        link_fingerprint: None,
                        link_online: None,
                        label: "Remote".to_owned(),
                        online: Some(true),
                        default_save_dir: None,
                        path_style: None,
                    };
                    view.submit_remote(&device, window, cx);
                });
                assert_eq!(submitted.take(), Some((Some(expected.to_owned()), hint)));
            });
        }
    }

    #[test]
    fn same_url_replacement_dispatches_hint_only_for_untouched_capture_rows() {
        use crate::model::devices::{DeviceEntry, DeviceKind};

        const NEXT: &str = "Replacement.pdf";
        for original_name in ["", "download.zip"] {
            for (manual, edit_url, output, kind, expected) in [
                (false, false, None, DeviceKind::Cloud, (Some(NEXT), true)),
                (false, false, None, DeviceKind::Paired, (Some(NEXT), true)),
                (true, false, None, DeviceKind::Cloud, (None, false)),
                (false, true, None, DeviceKind::Cloud, (None, false)),
                (false, false, Some(""), DeviceKind::Cloud, (None, false)),
                (
                    false,
                    false,
                    Some("Manual.pdf"),
                    DeviceKind::Paired,
                    (Some("Manual.pdf"), false),
                ),
            ] {
                with_download_view(|win, app| {
                    win.update(|view, window, cx| {
                        if manual {
                            view.urls
                                .update(cx, |input, cx| input.set_value(URL, window, cx));
                        }
                        view.add_captures(vec![capture(URL, original_name, 0)], window, cx);
                        assert_eq!(&*view.urls.read(cx).value(), URL);
                        if edit_url {
                            view.urls.update(cx, |input, cx| {
                                input.replace_all(URL.to_owned(), window, cx);
                            });
                        }
                        if let Some(output) = output {
                            view.urls.update(cx, |input, cx| {
                                input.set_cursor_position(Position::new(0, u32::MAX), window, cx);
                                input.insert(format!("\n  out={output}"), window, cx);
                            });
                        }
                    });
                    let dispatched = Rc::new(RefCell::new(Vec::new()));
                    win.update(|view, window, cx| {
                        let mut replacement = capture(URL, NEXT, 0);
                        replacement.transaction_id = "replacement".to_owned();
                        view.reconcile_captures(
                            &[replacement.clone()],
                            vec![replacement],
                            window,
                            cx,
                        );
                        let dispatched = dispatched.clone();
                        view.on_submit = Rc::new(move |submission, _, cx| {
                            let dispatched = dispatched.clone();
                            cx.spawn(async move |_| {
                                let report = run_submission(
                                    submission,
                                    |command| {
                                        let payload = match command {
                                            DownloadsCommand::RemoteDispatch(params) => Some((
                                                DeviceKind::Cloud,
                                                params.url,
                                                params.file_name,
                                                params.name_is_hint,
                                            )),
                                            DownloadsCommand::LinkDispatch(params) => Some((
                                                DeviceKind::Paired,
                                                params.url,
                                                params.file_name,
                                                params.name_is_hint,
                                            )),
                                            _ => None,
                                        };
                                        if let Some(payload) = payload {
                                            dispatched.borrow_mut().push(payload);
                                        }
                                        Box::pin(ready(Ok(DownloadsResult::Unit)))
                                    },
                                    SubmissionHooks::new(|_| ready(())),
                                )
                                .await;
                                assert!(!report.failed());
                            })
                            .detach();
                        });
                        view.submit_remote(
                            &DeviceEntry {
                                id: "remote".to_owned(),
                                kind,
                                link_fingerprint: None,
                                link_online: None,
                                label: "Remote".to_owned(),
                                online: Some(true),
                                default_save_dir: None,
                                path_style: None,
                            },
                            window,
                            cx,
                        );
                    });
                    app.run_until_parked();
                    assert_eq!(
                        dispatched.take(),
                        [(
                            kind,
                            URL.to_owned(),
                            expected.0.map(str::to_owned),
                            expected.1,
                        )],
                        "initial name {original_name:?}, manual {manual}, edited {edit_url}, out {output:?}",
                    );
                });
            }
        }
    }

    #[test]
    fn batch_capture_confirmations_keep_per_entry_name_intent() {
        const SECOND_URL: &str = "https://example.com/second.pdf";
        with_download_view(|win, app| {
            let confirmations = win.update(|view, window, cx| {
                view.urls.update(cx, |input, cx| {
                    input.set_value(format!("{SECOND_URL}\n  out=Edited.pdf"), window, cx);
                });
                let mut second = capture(SECOND_URL, "Edited.pdf", 0);
                second.transaction_id = "second".to_owned();
                view.add_captures(vec![capture(URL, "first.pdf", 0), second], window, cx);
                view.save_dir
                    .update(cx, |input, cx| input.set_value("/downloads", window, cx));
                let confirmations = record_capture_resolutions(view);
                view.submit(false, None, window, cx);
                confirmations
            });
            app.run_until_parked();
            let confirmations = confirmations.borrow();
            let result = confirmations
                .iter()
                .map(|params| {
                    (
                        params.transaction_id.as_str(),
                        params.file_name_explicit,
                        params
                            .request
                            .as_ref()
                            .expect("confirmed request")
                            .file_name
                            .as_str(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                result,
                [("second", true, "Edited.pdf"), ("t", false, "first.pdf")]
            );
        });
    }

    #[test]
    fn plan_probes_only_a_single_http_link() {
        let one = [entry("https://a.example/x.zip")];
        assert_eq!(
            probe_plan(&one, &[]),
            ProbePlan::Probe("https://a.example/x.zip".to_owned())
        );
        assert_eq!(
            probe_plan(&[entry("HTTP://a.example/x")], &[]),
            ProbePlan::Probe("HTTP://a.example/x".to_owned())
        );
        assert_eq!(probe_plan(&[], &[]), ProbePlan::None);
        assert_eq!(
            probe_plan(
                &[entry("https://a.example/1"), entry("https://a.example/2")],
                &[]
            ),
            ProbePlan::None
        );
        for url in [
            "magnet:?xt=urn:btih:aa",
            "ed2k://|file|x|1|ff|/",
            "thunder://QUFodHRw",
            "ftp://a.example/x",
        ] {
            assert_eq!(probe_plan(&[entry(url)], &[]), ProbePlan::None, "{url}");
        }
    }

    #[test]
    fn plan_reuses_capture_hints_instead_of_probing() {
        let url = "https://a.example/x.zip";
        assert_eq!(
            probe_plan(&[entry(url)], &[capture(url, " x.zip ", 0)]),
            ProbePlan::Capture(ProbeInfo {
                file_name: "x.zip".to_owned(),
                total_bytes: 0
            })
        );
        assert_eq!(
            probe_plan(&[entry(url)], &[capture(url, "", 1024)]),
            ProbePlan::Capture(ProbeInfo {
                file_name: String::new(),
                total_bytes: 1024
            })
        );
        // 捕获没带任何提示 / 是别的链接：照常探测。
        assert_eq!(
            probe_plan(&[entry(url)], &[capture(url, "", 0)]),
            ProbePlan::Probe(url.to_owned())
        );
        assert_eq!(
            probe_plan(&[entry(url)], &[capture("https://b.example/y", "y.zip", 5)]),
            ProbePlan::Probe(url.to_owned())
        );
    }

    #[test]
    fn only_resources_with_name_or_size_count_as_found() {
        let result = |verdict, file_name: &str, total_bytes| LinkProbeResult {
            verdict,
            final_url: String::new(),
            file_name: file_name.to_owned(),
            mime: String::new(),
            total_bytes,
            http_status: None,
        };
        assert_eq!(
            status_from(&result(LinkProbeVerdict::Resource, " a.iso ", 2048)),
            ProbeStatus::Found(ProbeInfo {
                file_name: "a.iso".to_owned(),
                total_bytes: 2048
            })
        );
        assert_eq!(
            status_from(&result(LinkProbeVerdict::Resource, "", 0)),
            ProbeStatus::Unavailable
        );
        assert_eq!(
            status_from(&result(LinkProbeVerdict::Resource, "a.iso", -1)),
            ProbeStatus::Found(ProbeInfo {
                file_name: "a.iso".to_owned(),
                total_bytes: 0
            })
        );
        for verdict in [LinkProbeVerdict::NotResource, LinkProbeVerdict::Unknown] {
            assert_eq!(
                status_from(&result(verdict, "a.iso", 9)),
                ProbeStatus::Unavailable
            );
        }
    }
}
