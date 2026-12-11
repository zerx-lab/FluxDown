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

    /// 作废进行中的探测并切到新状态。
    fn retarget(&mut self, target: Option<String>, status: ProbeStatus) {
        self.generation += 1;
        self.tasks.clear();
        self.target = target;
        self.status = status;
    }

    /// 链接自带的 `out=`（含浏览器捕获名）优先于探测名；不为批量链接预填名称。
    pub(super) fn file_name<'a>(&'a self, entries: &'a [UrlEntry]) -> &'a str {
        let [entry] = entries else {
            return "";
        };
        if !entry.file_name.is_empty() {
            return &entry.file_name;
        }
        match &self.status {
            ProbeStatus::Found(info) => &info.file_name,
            _ => "",
        }
    }
}

impl NewDownloadView {
    /// 链接 / 捕获变化后同步探测：满足条件才（防抖后）发请求，其余情况清除状态。
    pub(super) fn sync_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unavailable_capture().is_some()
            || (self.inferred_capture_target.is_some()
                && self.target != super::DispatchTarget::Local)
        {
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

    /// Only an explicit single-download edit overrides the entry name or engine naming.
    pub(super) fn rename_value(&self, cx: &App) -> String {
        if self.entries.len() != 1 || !matches!(self.rename_edit, RenameEdit::Custom) {
            return String::new();
        }
        self.rename.read(cx).value().trim().to_owned()
    }

    pub(super) fn rename_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.rename.read(cx).value();
        let text = value.trim();
        if text.is_empty() {
            // Leave the field empty while the user is typing a replacement.
            self.rename_edit = RenameEdit::Cleared;
        } else if !matches!(&self.rename_edit, RenameEdit::Automatic(name) if text == name.trim()) {
            self.rename_edit = RenameEdit::Custom;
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
        if let RenameEdit::Automatic(previous) = &mut self.rename_edit {
            let detected = self.probe.file_name(&self.entries);
            if detected != previous.as_str() {
                *previous = SharedString::from(detected);
                self.rename.update(cx, |input, cx| {
                    input.set_value(previous.clone(), window, cx)
                });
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
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use fluxdown_protocol::{
        ApplicationErrorCode, CategoryRouteDto, CategoryRuleDto, LinkProbeResult, LinkProbeVerdict,
        PendingCaptureDto, RpcErrorData,
    };
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{App, AppContext as _, Context, TestApp, TestAppWindow, Window};
    use gpui_component::input::InputEvent;

    use super::super::{
        CaptureQueueWakeup, DeviceEntry, DeviceKind, DispatchTarget, NewDownloadContext,
        NewDownloadSubmit,
    };
    use super::{NewDownloadView, ProbeInfo, ProbePlan, ProbeStatus, probe_plan, status_from};
    use crate::{
        controller::{DownloadsCommand, DownloadsPort, DownloadsResult, PortFuture},
        model::new_download::{UrlEntry, build_requests},
        submission::NewDownloadSubmission,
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
            file_size,
            referrer: String::new(),
            save_dir: String::new(),
            save_dir_is_category: None,
            has_cookies: false,
            header_names: Vec::new(),
            suggested_target: None,
            routing_error: None,
        }
    }

    const URL: &str = "https://example.com/download.zip";

    struct Offline;

    impl DownloadsPort for Offline {
        fn execute(&self, _: DownloadsCommand) -> PortFuture<DownloadsResult> {
            Box::pin(async { Err(RpcErrorData::new(ApplicationErrorCode::Internal, false)) })
        }
    }

    fn assert_name(view: &NewDownloadView, cx: &App, visible: &str, submitted: &str) {
        assert_eq!(&*view.rename.read(cx).value(), visible);
        let built = build_requests(&view.entries, &view.draft_options(false, None, cx));
        let item = built.items.first().expect("single download request");
        assert_eq!(item.file_name, submitted);
    }

    fn apply_probe(
        view: &mut NewDownloadView,
        name: &str,
        window: &mut Window,
        cx: &mut Context<NewDownloadView>,
    ) {
        view.probe
            .retarget(Some(URL.to_owned()), ProbeStatus::Probing);
        view.finish_probe(
            view.probe.generation,
            URL.to_owned(),
            Some(ProbeStatus::Found(ProbeInfo {
                file_name: name.to_owned(),
                total_bytes: 100,
            })),
            window,
            cx,
        );
    }

    fn with_download_view(check: impl FnOnce(&mut TestAppWindow<NewDownloadView>)) {
        with_download_submit(Rc::new(|_, _, _| {}), check);
    }

    fn with_download_submit(
        submit: NewDownloadSubmit,
        check: impl FnOnce(&mut TestAppWindow<NewDownloadView>),
    ) {
        with_download_context_submit(NewDownloadContext::default(), submit, check);
    }

    fn with_download_context_submit(
        context: NewDownloadContext,
        submit: NewDownloadSubmit,
        check: impl FnOnce(&mut TestAppWindow<NewDownloadView>),
    ) {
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
                context,
                Arc::new(Offline),
                submit,
                |_| None,
                window,
                cx,
            )
        });
        check(&mut win);
    }

    #[test]
    fn unavailable_rule_target_requires_explicit_destination_even_without_other_devices() {
        with_download_view(|win| {
            win.update(|view, window, cx| {
                let mut pending = capture(URL, "", 0);
                pending.save_dir = "/downloads".to_owned();
                pending.routing_error = Some("captureRoutingTargetUnavailable".to_owned());
                view.add_captures(vec![pending], window, cx);

                assert!(!view.can_submit(cx));
                assert!(view.render_target_picker(cx).is_some());
                view.on_offline_submit = Some(Rc::new(|_, _, _| {}));
                view.set_offline_available(true, window, cx);
                view.set_offline(true, window, cx);
                assert!(
                    view.can_submit(cx),
                    "Cloud Offline is an explicit destination"
                );
                view.set_offline(false, window, cx);
                assert!(
                    !view.can_submit(cx),
                    "returning to Direct still requires a device choice"
                );
                view.set_target(DispatchTarget::Local, window, cx);
                assert!(view.can_submit(cx));
            });
        });
    }

    #[test]
    fn removing_first_capture_keeps_the_matching_rule_target() {
        with_download_view(|win| {
            win.update(|view, window, cx| {
                let second_url = "https://example.com/second.zip";
                view.set_targets(
                    vec![DeviceEntry {
                        id: "phone".to_owned(),
                        kind: DeviceKind::Cloud,
                        link_fingerprint: None,
                        link_online: None,
                        label: "Phone".to_owned(),
                        online: Some(true),
                        default_save_dir: None,
                        path_style: None,
                    }],
                    window,
                    cx,
                );
                let mut first = capture(URL, "", 0);
                first.suggested_target = Some("cloud:phone".to_owned());
                let mut second = capture(second_url, "", 0);
                second.transaction_id = "second".to_owned();
                second.suggested_target.clone_from(&first.suggested_target);
                view.add_captures(vec![first, second], window, cx);

                view.urls
                    .update(cx, |input, cx| input.set_value(second_url, window, cx));
                view.refresh_entries(window, cx);
                assert_eq!(
                    view.target_entry().map(|entry| entry.id.as_str()),
                    Some("phone")
                );
                assert!(view.can_submit(cx));
            });
        });
    }

    #[test]
    fn inferred_capture_target_does_not_leak_to_replacement_links() {
        with_download_view(|win| {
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
                view.set_targets(vec![target], window, cx);
                let mut pending = capture(URL, "", 0);
                pending.suggested_target = Some("cloud:phone".to_owned());
                view.add_captures(vec![pending], window, cx);
                assert_eq!(
                    view.target,
                    super::super::DispatchTarget::Cloud("phone".to_owned())
                );
                view.set_targets(Vec::new(), window, cx);
                assert!(
                    !view.can_submit(cx),
                    "a missing inferred device must not become a local submission"
                );
                view.urls.update(cx, |input, cx| {
                    input.set_value("https://example.com/another.zip", window, cx)
                });
                view.refresh_entries(window, cx);
                assert_eq!(view.target, super::super::DispatchTarget::Local);
                assert!(view.inferred_capture_target.is_none());
                view.urls
                    .update(cx, |input, cx| input.set_value(URL, window, cx));
                view.refresh_entries(window, cx);
                assert_eq!(
                    view.target,
                    super::super::DispatchTarget::Cloud("phone".to_owned())
                );
                assert!(
                    !view.can_submit(cx),
                    "restoring the link restores its missing route"
                );
            });
        });
    }

    #[test]
    fn restoring_a_retained_capture_does_not_expand_its_url() {
        with_download_view(|win| {
            win.update(|view, window, cx| {
                let url = "https://example.com/capture[1-2].zip";
                let manual = "https://example.com/manual[1-2].zip";
                let mut pending = capture(url, "", 0);
                pending.suggested_target = Some("cloud:phone".to_owned());
                view.add_captures(vec![pending], window, cx);

                view.urls
                    .update(cx, |input, cx| input.set_value(manual, window, cx));
                view.refresh_entries(window, cx);
                assert_eq!(view.target, super::super::DispatchTarget::Local);
                let urls: Vec<_> = view
                    .entries
                    .iter()
                    .map(|entry| entry.url.as_str())
                    .collect();
                assert_eq!(
                    urls,
                    [
                        "https://example.com/manual1.zip",
                        "https://example.com/manual2.zip"
                    ]
                );

                view.urls.update(cx, |input, cx| {
                    input.set_value(format!("{url}\n{manual}"), window, cx)
                });
                view.refresh_entries(window, cx);
                let urls: Vec<_> = view
                    .entries
                    .iter()
                    .map(|entry| entry.url.as_str())
                    .collect();
                assert_eq!(
                    urls,
                    [
                        url,
                        "https://example.com/manual1.zip",
                        "https://example.com/manual2.zip"
                    ]
                );
                assert_eq!(
                    view.target,
                    super::super::DispatchTarget::Cloud("phone".to_owned())
                );
            });
        });
    }

    #[test]
    fn replacement_capture_waits_for_the_stale_url_to_be_removed() {
        with_download_view(|win| {
            win.update(|view, window, cx| {
                let mut original = capture(URL, "first.zip", 0);
                original.suggested_target = Some("cloud:phone".into());
                let mut replacement = original.clone();
                replacement.transaction_id = "replacement".into();
                view.add_captures(vec![original], window, cx);
                let pending = [replacement];
                let handed = Default::default();
                view.retain_captures(&pending, window, cx);
                assert!(view.fresh_captures(&pending, &handed, cx).is_empty());

                view.urls
                    .update(cx, |input, cx| input.set_value("", window, cx));
                view.refresh_entries(window, cx);
                let fresh = view.fresh_captures(&pending, &handed, cx);
                assert_eq!(
                    fresh.first().map(|capture| capture.transaction_id.as_str()),
                    Some("replacement")
                );
                view.add_captures(fresh, window, cx);
                assert!(view.unavailable_capture().is_none());
                assert_eq!(view.capture_for(URL).unwrap().transaction_id, "replacement");
            });
        });
    }

    #[test]
    fn deleted_capture_does_not_anchor_the_next_draft_but_can_still_be_retried() {
        with_download_view(|win| {
            win.update(|view, window, cx| {
                let mut first = capture(URL, "", 0);
                first.suggested_target = Some("cloud:phone".into());
                let mut next = capture("https://example.com/next.zip", "", 0);
                next.transaction_id = "next".into();
                next.suggested_target = Some("cloud:tablet".into());
                let handed = std::collections::HashSet::from([first.transaction_id.clone()]);
                let pending = [first.clone(), next];
                view.add_captures(vec![first], window, cx);
                assert!(view.fresh_captures(&pending, &handed, cx).is_empty());

                view.urls
                    .update(cx, |input, cx| input.set_value("", window, cx));
                view.refresh_entries(window, cx);
                view.retain_captures(&pending, window, cx);
                let fresh = view.fresh_captures(&pending, &handed, cx);
                assert_eq!(fresh.as_slice(), &pending[1..]);
                view.add_captures(fresh, window, cx);
                assert_eq!(view.target, DispatchTarget::Cloud("tablet".into()));

                view.urls
                    .update(cx, |input, cx| input.set_value(URL, window, cx));
                view.refresh_entries(window, cx);
                assert_eq!(view.target, DispatchTarget::Cloud("phone".into()));
                assert_eq!(view.capture_for(URL).unwrap().transaction_id, "t");
            });
        });
    }

    #[test]
    fn deferred_rule_capture_submits_to_its_own_destination_after_manual_draft_is_cleared() {
        for offline in [false, true] {
            let submissions = Rc::new(RefCell::new(Vec::new()));
            let output = Rc::clone(&submissions);
            with_download_submit(
                Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
                |win| {
                    win.update(|view, window, cx| {
                        view.set_targets(
                            ["desktop", "phone"]
                                .into_iter()
                                .map(|id| DeviceEntry {
                                    id: id.into(),
                                    kind: DeviceKind::Cloud,
                                    link_fingerprint: None,
                                    link_online: None,
                                    label: id.into(),
                                    online: Some(true),
                                    default_save_dir: None,
                                    path_style: None,
                                })
                                .collect(),
                            window,
                            cx,
                        );
                        view.append_urls(vec!["https://example.com/manual.zip".into()], window, cx);
                        view.set_target(DispatchTarget::Cloud("desktop".into()), window, cx);
                        view.remote_save_dir
                            .update(cx, |input, cx| input.set_value("/desktop-only", window, cx));
                        if offline {
                            view.on_offline_submit = Some(Rc::new(|_, _, _| {
                                panic!("a routed capture must not inherit the offline destination")
                            }));
                            view.set_offline_available(true, window, cx);
                            view.set_offline(true, window, cx);
                        }
                        let mut waiting = capture(URL, "", 0);
                        waiting.suggested_target = Some("cloud:phone".into());
                        let pending = [waiting];
                        let handed = Default::default();
                        assert!(view.fresh_captures(&pending, &handed, cx).is_empty());

                        cx.subscribe_in(
                            &cx.entity(),
                            window,
                            move |view, _, _: &CaptureQueueWakeup, window, cx| {
                                let fresh = view.fresh_captures(&pending, &handed, cx);
                                view.add_captures(fresh, window, cx);
                            },
                        )
                        .detach();

                        view.urls.update(cx, |input, cx| {
                            input.set_value(" \n", window, cx);
                            cx.emit(InputEvent::Change);
                        });
                    });
                    win.update(|view, window, cx| view.submit(false, None, window, cx));
                },
            );
            let submissions = submissions.borrow();
            let [NewDownloadSubmission::Remote(submission)] = submissions.as_slice() else {
                panic!("expected one routed remote submission after clearing the manual draft");
            };
            assert_eq!(submission.target, DispatchTarget::Cloud("phone".into()));
            assert_eq!(submission.save_dir, None);
            let [item] = submission.items.as_slice() else {
                panic!("expected only the deferred capture to be submitted");
            };
            assert_eq!(item.url, URL);
            assert_eq!(item.capture_id.as_deref(), Some("t"));
        }
    }

    #[test]
    fn deferred_capture_on_this_device_does_not_inherit_the_previous_drafts_credentials() {
        const MANUAL_URL: &str = "https://private.example.test/old.zip";
        const CAPTURE_REFERRER: &str = "https://example.com/new-source";
        let mut app = TestApp::new();
        let translator = app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            let catalog = I18nCatalog::load_embedded().expect("catalog");
            cx.new(|_| catalog.translator("en"))
        });
        let mut downloads = None;
        let window = app.open_window(|window, cx| {
            let view = cx.new(|cx| {
                NewDownloadView::new(
                    translator,
                    NewDownloadContext {
                        save_dir: "/downloads".into(),
                        initial_urls: vec![MANUAL_URL.into()],
                        ..Default::default()
                    },
                    Arc::new(Offline),
                    Rc::new(|_, _, _| {}),
                    |_| None,
                    window,
                    cx,
                )
            });
            downloads = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let downloads = downloads.unwrap();
        app.update(|cx| {
            cx.update_window(window.handle().into(), |_, window, cx| {
                downloads.update(cx, |view, cx| {
                    for (field, value) in [
                        (&view.http_user, "old-user"),
                        (&view.http_password, "old-password"),
                        (&view.referrer, MANUAL_URL),
                        (&view.user_agent, "old-user-agent"),
                    ] {
                        field.update(cx, |input, cx| input.set_value(value, window, cx));
                    }
                    view.auth_autofill.dirty = true;
                    view.save_site_auth = true;
                    view.cookie
                        .update(cx, |input, cx| input.set_value("session=old", window, cx));
                    view.add_header_row(window, cx);
                    let header = view.headers.last().unwrap();
                    header
                        .key
                        .update(cx, |input, cx| input.set_value("Authorization", window, cx));
                    header.value.update(cx, |input, cx| {
                        input.set_value("Bearer old-token", window, cx)
                    });

                    let mut waiting = capture(URL, "captured.zip", 0);
                    waiting.routing_error = Some("captureRoutingTargetUnavailable".into());
                    waiting.referrer = CAPTURE_REFERRER.into();
                    let pending = [waiting];
                    let handed = Default::default();
                    assert!(view.fresh_captures(&pending, &handed, cx).is_empty());
                    view.urls
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    view.refresh_entries(window, cx);
                    let fresh = view.fresh_captures(&pending, &handed, cx);
                    view.add_captures(fresh, window, cx);
                    view.set_target(DispatchTarget::Local, window, cx);
                    view.submit(false, None, window, cx);

                    let (request, transaction_id) = view.preview_request.as_ref().unwrap();
                    assert_eq!(transaction_id.as_deref(), Some("t"));
                    assert_eq!(request.url, URL);
                    assert_eq!(request.referrer, CAPTURE_REFERRER);
                    assert_eq!(request.cookies, "");
                    assert_eq!(request.http_user, "");
                    assert_eq!(request.http_password, "");
                    assert_eq!(request.user_agent, "");
                    assert!(!request.save_site_auth);
                    assert!(request.headers.is_none());
                });
            })
            .unwrap();
        });
    }

    #[test]
    fn remembered_no_category_keeps_explicit_capture_directories_but_not_category_prefills() {
        const BASE: &str = "/downloads";
        const CLASSIFIED: &str = "/classified";
        for manual in [false, true] {
            let submissions = Rc::new(RefCell::new(Vec::new()));
            let output = Rc::clone(&submissions);
            with_download_context_submit(
                NewDownloadContext {
                    save_dir: BASE.into(),
                    initial_urls: manual
                        .then(|| "https://example.com/manual.zip".to_owned())
                        .into_iter()
                        .collect(),
                    initial_category_mode: Some("none".into()),
                    category_route: Some(CategoryRouteDto {
                        rules: vec![CategoryRuleDto {
                            match_mode: "extension".into(),
                            extensions: vec!["zip".into()],
                            save_dir: CLASSIFIED.into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
                |win| {
                    win.update(|view, window, cx| {
                        let mut derived = capture(URL, "", 0);
                        derived.save_dir = CLASSIFIED.into();
                        derived.save_dir_is_category = Some(true);
                        let mut explicit = capture("https://example.com/explicit.zip", "", 0);
                        explicit.transaction_id = "explicit".into();
                        explicit.save_dir = CLASSIFIED.into();
                        explicit.save_dir_is_category = Some(false);
                        let mut legacy = capture("https://example.com/legacy.zip", "", 0);
                        legacy.transaction_id = "legacy".into();
                        legacy.save_dir = CLASSIFIED.into();
                        view.add_captures(vec![explicit, derived, legacy], window, cx);
                        view.submit(false, None, window, cx);
                    });
                },
            );
            let submissions = submissions.borrow();
            let [
                NewDownloadSubmission::Tasks {
                    common,
                    captures,
                    category_route,
                    ..
                },
            ] = submissions.as_slice()
            else {
                panic!("expected one local capture submission");
            };
            assert_eq!(common.save_dir, BASE);
            assert!(category_route.is_none());
            assert_eq!(
                captures
                    .iter()
                    .map(|capture| (
                        capture.transaction_id.as_str(),
                        capture.request.save_dir.as_str()
                    ))
                    .collect::<Vec<_>>(),
                [("explicit", CLASSIFIED), ("t", BASE), ("legacy", BASE)],
            );
        }
    }

    #[test]
    fn explicit_capture_directory_does_not_disable_auto_for_manual_rows() {
        const SHARED_CATEGORY: &str = "/zip";
        let submissions = Rc::new(RefCell::new(Vec::new()));
        let output = Rc::clone(&submissions);
        with_download_context_submit(
            NewDownloadContext {
                save_dir: "/downloads".into(),
                category_route: Some(CategoryRouteDto {
                    rules: vec![
                        CategoryRuleDto {
                            match_mode: "extension".into(),
                            extensions: vec!["zip".into()],
                            save_dir: SHARED_CATEGORY.into(),
                            ..Default::default()
                        },
                        CategoryRuleDto {
                            match_mode: "extension".into(),
                            extensions: vec!["bin".into()],
                            save_dir: "/bin".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            },
            Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
            |win| {
                win.update(|view, window, cx| {
                    let mut explicit = capture(URL, "", 0);
                    explicit.save_dir = SHARED_CATEGORY.into();
                    explicit.save_dir_is_category = Some(false);
                    view.add_captures(vec![explicit], window, cx);
                    view.append_urls(vec!["https://example.com/manual.bin".into()], window, cx);
                    view.submit(false, None, window, cx);
                });
            },
        );
        let submissions = submissions.borrow();
        let [
            NewDownloadSubmission::Tasks {
                captures,
                items,
                category_route: Some(route),
                ..
            },
        ] = submissions.as_slice()
        else {
            panic!("expected automatic category routing for the manual row");
        };
        assert_eq!(captures[0].request.save_dir, SHARED_CATEGORY);
        let [manual] = items.as_slice() else {
            panic!("expected the manual row alongside the capture");
        };
        assert_eq!(
            crate::model::save_dir_category::predict_save_dir(
                route,
                &manual.file_name,
                &manual.url
            ),
            Some("/bin")
        );
    }

    #[test]
    fn capture_batch_uses_form_directory_only_when_missing_or_overridden() {
        for override_dir in [None, Some("/chosen")] {
            let submissions = Rc::new(RefCell::new(Vec::new()));
            let output = Rc::clone(&submissions);
            with_download_submit(
                Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
                |win| {
                    win.update(|view, window, cx| {
                        let mut first = capture(URL, "", 0);
                        first.save_dir = "/first".into();
                        let mut second = capture("https://example.com/other.zip", "", 0);
                        second.transaction_id = "second".into();
                        second.save_dir = "/second".into();
                        let mut third = capture("https://example.com/no-directory.zip", "", 0);
                        third.transaction_id = "third".into();
                        view.add_captures(vec![first, second, third], window, cx);
                        if let Some(dir) = override_dir {
                            view.category_dir_manually_edited = true;
                            view.save_dir
                                .update(cx, |input, cx| input.set_value(dir, window, cx));
                        }
                        view.submit(false, None, window, cx);
                    });
                },
            );
            let submissions = submissions.borrow();
            let [NewDownloadSubmission::Tasks { captures, .. }] = submissions.as_slice() else {
                panic!("expected one local capture submission");
            };
            assert_eq!(
                captures
                    .iter()
                    .map(|capture| capture.request.save_dir.as_str())
                    .collect::<Vec<_>>(),
                [
                    override_dir.unwrap_or("/first"),
                    override_dir.unwrap_or("/second"),
                    override_dir.unwrap_or("/first"),
                ],
            );
        }
    }

    #[test]
    fn explicitly_chosen_paired_capture_keeps_its_fingerprint_when_the_roster_merges_it() {
        let submissions = Rc::new(RefCell::new(Vec::new()));
        let output = submissions.clone();
        with_download_submit(
            Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
            |win| {
                win.update(|view, window, cx| {
                    let paired = DeviceEntry {
                        id: "fingerprint".into(),
                        kind: DeviceKind::Paired,
                        link_fingerprint: None,
                        link_online: None,
                        label: "Phone".into(),
                        online: Some(true),
                        default_save_dir: None,
                        path_style: None,
                    };
                    let mut pending = capture(URL, "", 0);
                    pending.routing_error = Some("captureRoutingTargetUnavailable".into());
                    view.add_captures(vec![pending], window, cx);
                    view.set_targets(vec![paired.clone()], window, cx);
                    view.set_target(paired.target(), window, cx);
                    assert!(view.can_submit(cx));

                    let cloud = DeviceEntry {
                        id: "cloud-id".into(),
                        kind: DeviceKind::Cloud,
                        ..paired
                    };
                    let merged = DeviceEntry {
                        link_fingerprint: Some("fingerprint".into()),
                        link_online: Some(false),
                        ..cloud.clone()
                    };
                    view.set_targets(vec![merged.clone()], window, cx);
                    assert!(view.can_submit(cx));
                    view.set_targets(vec![cloud], window, cx);
                    assert!(
                        !view.can_submit(cx),
                        "the cloud ID cannot replace a missing pairing"
                    );
                    view.set_targets(vec![merged], window, cx);
                    view.submit(false, None, window, cx);
                });
            },
        );
        let submissions = submissions.borrow();
        let [NewDownloadSubmission::Remote(submission)] = submissions.as_slice() else {
            panic!("expected one routed remote submission after the pairing returned");
        };
        assert_eq!(
            submission.target,
            DispatchTarget::Paired("fingerprint".into())
        );
        assert_eq!(submission.items[0].capture_id.as_deref(), Some("t"));
    }

    #[test]
    fn confirming_the_merged_device_for_a_mixed_draft_keeps_the_paired_route() {
        let submissions = Rc::new(RefCell::new(Vec::new()));
        let output = Rc::clone(&submissions);
        with_download_submit(
            Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
            |win| {
                win.update(|view, window, cx| {
                    view.set_targets(
                        vec![DeviceEntry {
                            id: "cloud-id".into(),
                            kind: DeviceKind::Cloud,
                            link_fingerprint: Some("fingerprint".into()),
                            link_online: Some(false),
                            label: "Phone".into(),
                            online: Some(true),
                            default_save_dir: None,
                            path_style: None,
                        }],
                        window,
                        cx,
                    );
                    let mut pending = capture(URL, "", 0);
                    pending.suggested_target = Some("link:fingerprint".into());
                    view.add_captures(vec![pending], window, cx);
                    let mixed = format!("{URL}\nhttps://example.com/manual.zip");
                    view.urls
                        .update(cx, |input, cx| input.set_value(mixed, window, cx));
                    view.refresh_entries(window, cx);
                    assert!(
                        !view.can_submit(cx),
                        "added links require a destination choice"
                    );

                    let (target, _, _) = view.target_picker_options().pop().expect("Phone option");
                    view.set_target(target, window, cx);
                    assert!(view.can_submit(cx));
                    view.submit(false, None, window, cx);
                });
            },
        );
        let submissions = submissions.borrow();
        let [NewDownloadSubmission::Remote(submission)] = submissions.as_slice() else {
            panic!("expected one mixed remote submission");
        };
        assert_eq!(
            submission.target,
            DispatchTarget::Paired("fingerprint".into())
        );
        assert_eq!(
            submission
                .items
                .iter()
                .find(|item| item.url == URL)
                .unwrap()
                .capture_id
                .as_deref(),
            Some("t")
        );
        assert!(
            submission
                .items
                .iter()
                .any(|item| item.url == "https://example.com/manual.zip")
        );
    }

    #[test]
    fn mixed_cloud_route_does_not_switch_to_the_attached_online_link() {
        const MANUAL: &str = "https://example.com/manual.zip";
        for routed in [true, false] {
            let submissions = Rc::new(RefCell::new(Vec::new()));
            let output = Rc::clone(&submissions);
            with_download_submit(
                Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
                |win| {
                    win.update(|view, window, cx| {
                        let merged = DeviceEntry {
                            id: "cloud-id".into(),
                            kind: DeviceKind::Cloud,
                            link_fingerprint: Some("fingerprint".into()),
                            link_online: Some(true),
                            label: "Phone".into(),
                            online: Some(true),
                            default_save_dir: None,
                            path_style: None,
                        };
                        view.set_targets(vec![merged], window, cx);
                        if routed {
                            let mut pending = capture(URL, "", 0);
                            pending.suggested_target = Some("cloud:cloud-id".into());
                            view.add_captures(vec![pending], window, cx);
                        } else {
                            view.append_urls(vec![URL.into()], window, cx);
                        }
                        view.append_urls(vec![MANUAL.into()], window, cx);
                        let (target, _, _) =
                            view.target_picker_options().pop().expect("Phone option");
                        view.set_target(target, window, cx);
                        view.submit(false, None, window, cx);
                    });
                },
            );
            let submissions = submissions.borrow();
            let [NewDownloadSubmission::Remote(submission)] = submissions.as_slice() else {
                panic!("expected one remote submission");
            };
            assert_eq!(
                submission.target,
                if routed {
                    DispatchTarget::Cloud("cloud-id".into())
                } else {
                    DispatchTarget::Paired("fingerprint".into())
                }
            );
            assert_eq!(
                submission
                    .items
                    .iter()
                    .map(|item| (item.url.as_str(), item.capture_id.as_deref()))
                    .collect::<Vec<_>>(),
                [(URL, routed.then_some("t")), (MANUAL, None)]
            );
        }
    }

    #[test]
    fn vanished_capture_blocks_submission_until_its_link_is_removed() {
        let submissions = Rc::new(RefCell::new(Vec::new()));
        let output = submissions.clone();
        with_download_submit(
            Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
            |win| {
                win.update(|view, window, cx| {
                    let mut pending = capture(URL, "download.zip", 0);
                    pending.save_dir = "/downloads".into();
                    pending.suggested_target = Some("cloud:phone".into());
                    view.set_targets(
                        vec![DeviceEntry {
                            id: "phone".into(),
                            kind: DeviceKind::Cloud,
                            link_fingerprint: None,
                            link_online: None,
                            label: "Phone".into(),
                            online: Some(true),
                            default_save_dir: None,
                            path_style: None,
                        }],
                        window,
                        cx,
                    );
                    view.add_captures(vec![pending], window, cx);
                    assert!(view.can_submit(cx));

                    view.urls.update(cx, |input, cx| {
                        input.set_value(
                            format!("https://example.com/part[1-1001].zip\n{URL}"),
                            window,
                            cx,
                        );
                    });
                    view.refresh_entries(window, cx);
                    view.retain_captures(&[], window, cx);
                    view.urls
                        .update(cx, |input, cx| input.set_value(URL, window, cx));
                    view.refresh_entries(window, cx);
                    assert_eq!(
                        view.unavailable_capture()
                            .map(|capture| capture.transaction_id.as_str()),
                        Some("t")
                    );
                    assert!(!view.can_submit(cx));
                    view.set_target(DispatchTarget::Local, window, cx);
                    assert!(!view.can_submit(cx));
                    view.submit(false, None, window, cx);

                    view.urls
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    view.refresh_entries(window, cx);
                    view.urls
                        .update(cx, |input, cx| input.set_value(URL, window, cx));
                    view.refresh_entries(window, cx);
                    assert!(view.capture_for(URL).is_none());
                    assert!(
                        view.can_submit(cx),
                        "re-entering the removed link is a manual download"
                    );
                });
            },
        );
        assert!(
            submissions.borrow().is_empty(),
            "the stale capture must not be submitted as a plain URL"
        );
    }

    #[test]
    fn routed_refusal_keeps_exact_capture_and_draft_without_replaying_lost_delivery() {
        let submissions = Rc::new(RefCell::new(Vec::new()));
        let output = submissions.clone();
        with_download_submit(
            Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
            |win| {
                win.update(|view, window, cx| {
                    let entry = DeviceEntry {
                        id: "phone".to_owned(),
                        kind: DeviceKind::Cloud,
                        link_fingerprint: None,
                        link_online: None,
                        label: "Phone".to_owned(),
                        online: Some(true),
                        default_save_dir: None,
                        path_style: None,
                    };
                    view.set_targets(vec![entry], window, cx);
                    let mut lost = capture(URL, "", 0);
                    lost.suggested_target = Some("cloud:phone".to_owned());
                    let mut refused = capture("https://example.com/retry.zip", "chosen.zip", 0);
                    refused.transaction_id = "refused".to_owned();
                    refused.suggested_target.clone_from(&lost.suggested_target);
                    view.add_captures(vec![lost, refused], window, cx);
                    view.remote_save_dir.update(cx, |input, cx| {
                        input.set_value("/chosen/folder", window, cx);
                    });
                    assert!(view.can_submit(cx));
                    view.submit(false, None, window, cx);
                    assert!(!view.can_submit(cx), "routed submission must not overlap");

                    let submitted_draft = view.urls.read(cx).value();
                    let oversized =
                        format!("{submitted_draft}\nhttps://example.com/part[1-1001].zip");
                    view.urls.update(cx, |input, cx| {
                        input.set_value(oversized.clone(), window, cx);
                    });
                    view.refresh_entries(window, cx);
                    assert!(view.ranges.limit_exceeded);

                    // The last pending snapshot still contains both transactions.
                    // Only the refusal receipt proves a second attempt is safe.
                    assert!(view.finish_routed_remote(&["refused".into()], window, cx));
                    assert_eq!(&*view.urls.read(cx).value(), oversized.as_str());
                    assert!(!view.can_submit(cx), "the range still needs editing");
                    view.urls.update(cx, |input, cx| {
                        input.set_value(submitted_draft, window, cx);
                    });
                    view.refresh_entries(window, cx);
                    assert_eq!(view.target, DispatchTarget::Cloud("phone".to_owned()));
                    assert!(view.can_submit(cx));
                    view.submit(false, None, window, cx);
                });
            },
        );
        let submissions = submissions.borrow();
        let [
            NewDownloadSubmission::Remote(first),
            NewDownloadSubmission::Remote(retry),
        ] = submissions.as_slice()
        else {
            panic!("expected the initial and retried remote submissions");
        };
        assert_eq!(first.items.len(), 2);
        let [retry_item] = retry.items.as_slice() else {
            panic!("the unresolved delivery must not be dispatched again");
        };
        assert_eq!(retry_item.url, "https://example.com/retry.zip");
        assert_eq!(retry_item.file_name.as_deref(), Some("chosen.zip"));
        assert_eq!(retry_item.capture_id.as_deref(), Some("refused"));
        assert_eq!(retry.save_dir.as_deref(), Some("/chosen/folder"));
    }

    #[test]
    fn routed_settlement_keeps_command_hints_and_literal_urls_on_the_next_submit() {
        const SETTLED: &str = "https://example.com/part1.zip";
        const LITERAL: &str = "https://example.com/part[1-2].zip";
        const MANUAL: &str = "https://example.com/other[1-2].zip";
        const HEADER: &str = "--header \"X-Required: it's required\"";
        let command = format!("aria2c {HEADER} -o 'literal.zip' \\\n  '{LITERAL}'\n{MANUAL}");

        for (edited_draft, standalone) in [
            (format!("{SETTLED}\n  out=old.zip\n{command}"), true),
            (
                format!(
                    "aria2c -Z {HEADER} '{SETTLED}' \\\n  '{LITERAL}'\n  out=literal.zip\n{MANUAL}"
                ),
                false,
            ),
        ] {
            let submissions = Rc::new(RefCell::new(Vec::new()));
            let output = submissions.clone();
            with_download_submit(
                Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
                |win| {
                    win.update(|view, window, cx| {
                        let phone = DeviceEntry {
                            id: "phone".into(),
                            kind: DeviceKind::Cloud,
                            link_fingerprint: None,
                            link_online: None,
                            label: "Phone".into(),
                            online: Some(true),
                            default_save_dir: None,
                            path_style: None,
                        };
                        view.set_targets(vec![phone], window, cx);
                        let mut pending = capture(SETTLED, "old.zip", 0);
                        pending.suggested_target = Some("cloud:phone".into());
                        view.add_captures(vec![pending], window, cx);
                        view.submit(false, None, window, cx);

                        view.urls.update(cx, |input, cx| {
                            input.set_value(edited_draft, window, cx);
                        });
                        view.refresh_entries(window, cx);
                        assert!(view.finish_routed_remote(&[], window, cx));
                        if standalone {
                            assert_eq!(&*view.urls.read(cx).value(), command.as_str());
                        }
                        assert_eq!(view.ranges.generated_count, 2);
                        view.refresh_entries(window, cx);
                        view.set_target(DispatchTarget::Local, window, cx);
                        view.save_dir.update(cx, |input, cx| {
                            input.set_value("/downloads", window, cx);
                        });
                        view.submit(false, None, window, cx);
                    });
                },
            );
            let submissions = submissions.borrow();
            let [
                NewDownloadSubmission::Remote(first),
                NewDownloadSubmission::Tasks {
                    items,
                    common,
                    captures,
                    ..
                },
            ] = submissions.as_slice()
            else {
                panic!("expected the routed capture followed by a local batch");
            };
            assert_eq!(first.items[0].url, SETTLED);
            assert!(captures.is_empty());
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.url.as_str())
                    .collect::<Vec<_>>(),
                [
                    LITERAL,
                    "https://example.com/other1.zip",
                    "https://example.com/other2.zip"
                ]
            );
            assert_eq!(items[0].file_name, "literal.zip");
            assert_eq!(
                common
                    .headers
                    .as_ref()
                    .and_then(|headers| headers.get("X-Required"))
                    .map(String::as_str),
                Some("it's required")
            );
        }
    }

    #[test]
    fn routed_settlement_removes_an_exact_capture_retyped_while_sending() {
        for url in [
            "https://example.com/capture[1-2].zip",
            "https://example.com/capture.zip?next=magnet:?example",
            "https://example.com/capture.zip?next=ed2k://example",
        ] {
            assert_retyped_capture_is_settled(url);
        }
    }

    fn assert_retyped_capture_is_settled(settled: &str) {
        const NEXT: &str = "https://example.com/new.zip";
        let submissions = Rc::new(RefCell::new(Vec::new()));
        let output = submissions.clone();
        with_download_submit(
            Rc::new(move |submission, _, _| output.borrow_mut().push(submission)),
            |win| {
                win.update(|view, window, cx| {
                    let phone = DeviceEntry {
                        id: "phone".into(),
                        kind: DeviceKind::Cloud,
                        link_fingerprint: None,
                        link_online: None,
                        label: "Phone".into(),
                        online: Some(true),
                        default_save_dir: None,
                        path_style: None,
                    };
                    let target = phone.target();
                    view.set_targets(vec![phone], window, cx);
                    let mut pending = capture(settled, "", 0);
                    pending.suggested_target = Some("cloud:phone".into());
                    view.add_captures(vec![pending], window, cx);
                    view.submit(false, None, window, cx);

                    view.urls
                        .update(cx, |input, cx| input.set_value(NEXT, window, cx));
                    view.refresh_entries(window, cx);
                    view.urls.update(cx, |input, cx| {
                        input.set_value(format!("{settled}\n{NEXT}"), window, cx);
                    });
                    view.refresh_entries(window, cx);
                    assert!(view.finish_routed_remote(&[], window, cx));
                    assert_eq!(&*view.urls.read(cx).value(), NEXT);

                    view.refresh_entries(window, cx);
                    view.set_target(target, window, cx);
                    view.submit(false, None, window, cx);
                });
            },
        );
        let submissions = submissions.borrow();
        let [
            NewDownloadSubmission::Remote(first),
            NewDownloadSubmission::Remote(next),
        ] = submissions.as_slice()
        else {
            panic!("expected the routed capture and one subsequent dispatch");
        };
        let [initial] = first.items.as_slice() else {
            panic!("expected one literal capture");
        };
        assert_eq!(initial.url, settled);
        let [item] = next.items.as_slice() else {
            panic!("the settled capture must not reappear in the next dispatch");
        };
        assert_eq!(item.url, NEXT);
        assert!(item.capture_id.is_none());
    }

    #[test]
    fn offline_mode_never_probes_and_direct_mode_resumes() {
        with_download_view(|win| {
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
        with_download_view(|win| {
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

        with_download_view(|win| {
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

        with_download_view(|win| {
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
        with_download_view(|win| {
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
                    .map(|item| item.file_name.as_str())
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
