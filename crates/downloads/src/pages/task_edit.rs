//! 任务编辑：「更换链接」「修改线程数」与「编辑代理」对话框及其提交流程。
//!
//! 入口：下载页右键 / 应用菜单，以及任务详情「常规」页（停靠面板与独立详情窗口共用）。
//! 失败与成功提示推送到打开对话框的窗口；代理变更的失败任务由 daemon 直接重试。

use std::{rc::Rc, sync::Arc};

use fluxdown_protocol::{MAX_TASK_SEGMENTS, RpcErrorData};
use fluxdown_ui_components::toast;
use fluxdown_ui_components::{
    ControlExt as _, DialogIntent, dialog_footer, dialog_title, field_error, field_hint, form,
    form_field, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    WindowExt as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
};

use crate::{
    actions::{ChangeSelectedSegments, ChangeSelectedUrl, EditSelectedTask},
    components::{
        task_table::{TaskMenuFacts, task_menu_facts_for, url_has_prefix},
        threads_risk::{parse_segments_input, threads_risk_callout},
    },
    controller::{BrowserRecoverySource, DownloadsCommand, DownloadsPort, DownloadsResult},
    model::{RowKey, TaskState, TaskStore},
    pages::downloads::DownloadView,
    strings::{DownloadStrings, change_url_error_text, error_text, set_segments_error_text},
};

/// 线程数输入 → 线程数：必须是 `0..=MAX_TASK_SEGMENTS` 的整数（0 = 自动）；空串 / 非数字 /
/// 负数 / 超限 → `None`。
fn parse_task_segments(input: &str) -> Option<i32> {
    let value = i32::try_from(input.trim().parse::<i64>().ok()?).ok()?;
    (0..=MAX_TASK_SEGMENTS).contains(&value).then_some(value)
}

/// 「修改线程数」对话框内容：输入框 + 风险提示 + 说明 + 校验错误。
struct SegmentsForm {
    translator: Entity<Translator>,
    input: Entity<InputState>,
    error: Option<SharedString>,
    label: SharedString,
    field_hint: SharedString,
    note: SharedString,
    invalid: SharedString,
    /// 输入变化即清错误并重绘（风险提示随输入联动）。
    _watch: Subscription,
}

impl SegmentsForm {
    fn new(
        strings: &DownloadStrings,
        translator: Entity<Translator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0")
                .validate(|text, _| text.chars().all(|c| c.is_ascii_digit()))
        });
        let watch = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        });
        Self {
            translator,
            input,
            error: None,
            label: strings.edit_threads_label.clone(),
            field_hint: strings.edit_threads_zero_hint.clone(),
            note: strings.edit_threads_hint.clone(),
            invalid: strings.edit_threads_invalid.clone(),
            _watch: watch,
        }
    }

    /// 解析当前输入；非法时在表单内显示错误并返回 `None`。
    fn parse(&mut self, cx: &mut Context<Self>) -> Option<i32> {
        let parsed = parse_task_segments(&self.input.read(cx).value());
        if parsed.is_none() {
            self.error = Some(self.invalid.clone());
            cx.notify();
        }
        parsed
    }
}

impl Render for SegmentsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let segments = parse_segments_input(&self.input.read(cx).value());
        form(cx)
            .child(form_field(
                self.label.clone(),
                Input::new(&self.input).control(cx).w_full(),
                Some(self.field_hint.clone()),
                cx,
            ))
            .child(threads_risk_callout(
                "task-segments-threads-risk",
                segments,
                self.translator.read(cx),
            ))
            .child(field_hint(self.note.clone(), cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(field_error(error, cx))
            })
    }
}

/// 新链接的协议类别（对齐引擎 `change_task_url`：http(s) / ftp，或待解封装的 `thunder://`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UrlKind {
    Http,
    Ftp,
    Thunder,
}

fn url_kind(url: &str) -> Option<UrlKind> {
    if url_has_prefix(url, &["http://", "https://"]) {
        Some(UrlKind::Http)
    } else if url_has_prefix(url, &["ftp://"]) {
        Some(UrlKind::Ftp)
    } else if url_has_prefix(url, &["thunder://"]) {
        Some(UrlKind::Thunder)
    } else {
        None
    }
}

/// 更换链接的客户端预校验失败原因（与引擎稳定错误码一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UrlError {
    /// `invalid-url`：空串。
    Invalid,
    /// `protocol-unsupported`：不是 http(s) / ftp / thunder。
    Unsupported,
    /// `protocol-mismatch`：HTTP ↔ FTP 跨协议换源。
    Mismatch,
}

impl UrlError {
    fn text_key(self) -> &'static str {
        match self {
            Self::Invalid => "webChangeUrlErrInvalidUrl",
            Self::Unsupported => "webChangeUrlErrProtocolUnsupported",
            Self::Mismatch => "webChangeUrlErrProtocolMismatch",
        }
    }
}

/// 校验新链接：trim 后非空；scheme 为 http(s) / ftp / thunder（忽略大小写）；非 thunder 时
/// 协议类别须与当前链接一致（thunder 要先解码才知道真实协议，交给引擎判定）。
/// 通过则返回 trim 后的链接。
fn validate_new_url(current: &str, input: &str) -> Result<String, UrlError> {
    let url = input.trim();
    if url.is_empty() {
        return Err(UrlError::Invalid);
    }
    match url_kind(url) {
        None => Err(UrlError::Unsupported),
        Some(UrlKind::Thunder) => Ok(url.to_owned()),
        Some(new) => match url_kind(current) {
            Some(old) if old == new => Ok(url.to_owned()),
            Some(UrlKind::Http | UrlKind::Ftp) => Err(UrlError::Mismatch),
            _ => Err(UrlError::Unsupported),
        },
    }
}

/// 「更换链接」预校验结果。
enum UrlCheck {
    /// 与当前链接相同：无需请求。
    Unchanged,
    Changed(String),
    /// 已在表单内显示错误。
    Invalid,
}

enum SourceLookup {
    NotApplicable,
    Loading,
    Unavailable,
    Found(Rc<BrowserRecoverySource>),
}

/// 「更换链接」对话框内容：浏览器来源、URL 输入框与内联校验错误。
struct UrlForm {
    target: Rc<TaskEditTarget>,
    source: SourceLookup,
    input: Entity<InputState>,
    error: Option<SharedString>,
    current_url: String,
    /// 输入变化即清错误。
    _watch: Subscription,
}

impl UrlForm {
    fn new(
        target: Rc<TaskEditTarget>,
        current_url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let http = url_kind(&current_url) == Some(UrlKind::Http);
        let input = cx.new(|cx| {
            let input = InputState::new(window, cx)
                .placeholder(target.strings.change_url_placeholder.clone());
            if http {
                input
            } else {
                input.default_value(current_url.clone())
            }
        });
        let watch = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        });
        let source = if http {
            let load = target.port.execute(DownloadsCommand::TaskRecoverySource {
                task_id: target.key.task_id().to_owned(),
            });
            cx.spawn(async move |form, cx| {
                let source = match load.await {
                    Ok(DownloadsResult::TaskRecoverySource(Some(source))) => {
                        SourceLookup::Found(Rc::new(source))
                    }
                    Ok(_) | Err(_) => SourceLookup::Unavailable,
                };
                let Ok(()) = form.update(cx, |form, cx| {
                    form.source = source;
                    cx.notify();
                }) else {
                    // The dialog closed before its own lookup completed.
                    return;
                };
            })
            .detach();
            SourceLookup::Loading
        } else {
            SourceLookup::NotApplicable
        };
        Self {
            target,
            source,
            input,
            error: None,
            current_url,
            _watch: watch,
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) -> UrlCheck {
        match validate_new_url(&self.current_url, &self.input.read(cx).value()) {
            Ok(url) if url == self.current_url => UrlCheck::Unchanged,
            Ok(url) => UrlCheck::Changed(url),
            Err(error) => {
                let t = self.target.translator.read(cx);
                self.error = Some(t.text(error.text_key()).into());
                cx.notify();
                UrlCheck::Invalid
            }
        }
    }
}

impl Render for UrlForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.target.translator.read(cx);
        let http = !matches!(self.source, SourceLookup::NotApplicable);
        let progress_hint = if http {
            "webChangeUrlProgressHint"
        } else {
            "webChangeUrlRestartHint"
        };
        form(cx)
            .when(http, |form| {
                form.child(render_browser_source(&self.source, &self.target, t, cx))
            })
            .child(form_field(
                self.target.strings.change_url_label.clone(),
                Input::new(&self.input).control(cx).w_full(),
                http.then(|| t.text("webChangeUrlPasteHint").into()),
                cx,
            ))
            .when_some(self.error.clone(), |this, error| {
                this.child(field_error(error, cx))
            })
            .child(field_hint(t.text(progress_hint).to_owned(), cx))
    }
}

fn render_browser_source(
    state: &SourceLookup,
    target: &Rc<TaskEditTarget>,
    t: &Translator,
    cx: &App,
) -> Div {
    let source = match state {
        SourceLookup::Loading => {
            return field_hint(t.text("webChangeUrlSourceLoading").to_owned(), cx);
        }
        SourceLookup::Found(source) if target.matches_source(source) => source,
        _ => return field_hint(t.text("webChangeUrlNoSource").to_owned(), cx),
    };
    let (label, hint, open, copy, copied) = if source.first_request {
        (
            "webChangeUrlFirstRequest",
            "webChangeUrlFirstRequestHint",
            "webChangeUrlOpenFirstRequest",
            "webChangeUrlCopyFirstRequest",
            "webChangeUrlFirstRequestCopied",
        )
    } else {
        (
            "webChangeUrlBrowserPage",
            "webChangeUrlBrowserPageHint",
            "detailOpenSourcePage",
            "detailCopySourcePage",
            "detailSourcePageCopied",
        )
    };
    let origin = SharedString::from(source.origin.clone());
    let copied = SharedString::from(t.text(copied).to_owned());
    let open_source = Rc::clone(source);
    let copy_source = Rc::clone(source);
    let open_target = Rc::clone(target);
    let copy_target = Rc::clone(target);
    let actions = h_flex()
        .flex_wrap()
        .gap(px(8.))
        .child(
            Button::new("change-url-open-source")
                .outline()
                .control(cx)
                .label(t.text(open).to_owned())
                .on_click(move |_, _, cx| {
                    if open_target.matches_source(&open_source) {
                        cx.open_url(&open_source.url);
                    }
                }),
        )
        .child(
            Button::new("change-url-copy-source")
                .outline()
                .control(cx)
                .label(t.text(copy).to_owned())
                .on_click(move |_, window, cx| {
                    if copy_target.matches_source(&copy_source) {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_source.url.clone()));
                        window.push_notification(toast::success(copied.clone()), cx);
                    }
                }),
        );
    form_field(
        t.text(label).to_owned(),
        div()
            .id("change-url-source-origin")
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_middle()
            .child(origin.clone())
            .tooltip(move |window, cx| tooltip_view(origin.clone(), window, cx)),
        Some(t.text(hint).into()),
        cx,
    )
    .child(actions)
}

/// 打开编辑对话框所需的上下文：下载页（右键 / 应用菜单）、停靠详情面板与独立详情窗口共用。
/// 结果（失败 / 成功提示）推送到打开对话框的窗口。
pub(crate) struct TaskEditTarget {
    pub(crate) key: RowKey,
    pub(crate) store: Rc<TaskStore>,
    pub(crate) port: Arc<dyn DownloadsPort>,
    pub(crate) strings: DownloadStrings,
    pub(crate) translator: Entity<Translator>,
    pub(crate) categories: Vec<fluxdown_protocol::CustomCategoryDto>,
    pub(crate) user_agent_presets: Vec<fluxdown_protocol::user_agent_presets::UserAgentPreset>,
}

impl TaskEditTarget {
    fn matches_source(&self, source: &BrowserRecoverySource) -> bool {
        self.store
            .get(&self.key)
            .is_some_and(|task| task.share_url() == source.task_url)
    }

    pub(super) fn allows(&self, allow: fn(&TaskMenuFacts) -> bool) -> bool {
        task_menu_facts_for(&self.store, &self.key).is_some_and(|facts| allow(&facts))
    }
}

/// 「更换链接」：HTTP(S) 可从浏览器来源取回新链接，手动输入不等待来源查询。
pub(crate) fn open_change_url_dialog(target: TaskEditTarget, window: &mut Window, cx: &mut App) {
    if EditKind::ChangeUrl
        .current_state(&target.store, &target.key)
        .is_none()
    {
        return;
    }
    let Some(current_url) = target.store.get(&target.key).map(|row| row.url.clone()) else {
        return;
    };
    let title = target.strings.change_url_title.clone();
    let ok_label = target.strings.confirm.clone();
    let cancel_label = target.strings.cancel.clone();
    let target = Rc::new(target);
    let form_entity = cx.new(|cx| UrlForm::new(Rc::clone(&target), current_url, window, cx));
    let dialog_form = form_entity.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let content_form = dialog_form.clone();
        let ok_form = dialog_form.clone();
        let target = Rc::clone(&target);
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(px(520.))
            .content(move |content, _, _| content.child(content_form.clone()))
            .footer(dialog_footer(
                Some(cancel_label.clone()),
                ok_label.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                let url = match ok_form.update(cx, |form, cx| form.check(cx)) {
                    UrlCheck::Invalid => return false,
                    // 与当前链接相同：无需请求，直接关闭。
                    UrlCheck::Unchanged => return true,
                    UrlCheck::Changed(url) => url,
                };
                let task_id = target.key.task_id().to_owned();
                submit_task_edit(
                    &target,
                    DownloadsCommand::ChangeUrl { task_id, url },
                    EditKind::ChangeUrl,
                    window,
                    cx,
                );
                true
            })
    });
    let input = form_entity.read(cx).input.clone();
    input.update(cx, |state, cx| state.focus(window, cx));
}

/// 「修改线程数」：确认后下发 `SetSegments`。任务不满足条件时无操作。
pub(crate) fn open_change_segments_dialog(
    target: TaskEditTarget,
    window: &mut Window,
    cx: &mut App,
) {
    if EditKind::SetSegments
        .current_state(&target.store, &target.key)
        .is_none()
    {
        return;
    }
    let title = target.strings.edit_threads_title.clone();
    let ok_label = target.strings.confirm.clone();
    let cancel_label = target.strings.cancel.clone();
    let translator = target.translator.clone();
    let strings = target.strings.clone();
    let form_entity = cx.new(|cx| SegmentsForm::new(&strings, translator, window, cx));
    let dialog_form = form_entity.clone();
    let target = Rc::new(target);
    window.open_dialog(cx, move |dialog, _, cx| {
        let content_form = dialog_form.clone();
        let ok_form = dialog_form.clone();
        let target = Rc::clone(&target);
        dialog
            .title(dialog_title(title.clone(), cx))
            .w(px(520.))
            .content(move |content, _, _| content.child(content_form.clone()))
            .footer(dialog_footer(
                Some(cancel_label.clone()),
                ok_label.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                let Some(segments) = ok_form.update(cx, |form, cx| form.parse(cx)) else {
                    return false;
                };
                let task_id = target.key.task_id().to_owned();
                submit_task_edit(
                    &target,
                    DownloadsCommand::SetSegments { task_id, segments },
                    EditKind::SetSegments,
                    window,
                    cx,
                );
                true
            })
    });
    let input = form_entity.read(cx).input.clone();
    input.update(cx, |state, cx| state.focus(window, cx));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    ChangeUrl,
    SetSegments,
}

impl EditKind {
    fn current_state(self, store: &TaskStore, key: &RowKey) -> Option<TaskState> {
        let facts = task_menu_facts_for(store, key)?;
        let allowed = match self {
            Self::ChangeUrl => facts.can_change_url(),
            Self::SetSegments => facts.can_change_segments(),
        };
        allowed.then_some(facts.state)
    }
}

/// 编辑命令本身失败，或编辑成功后补发的 `Resume` 失败。
enum EditFailure {
    Edit(RpcErrorData),
    Resume(RpcErrorData),
}

/// 下发编辑命令；成功后失败态任务串行补发 `Resume`。失败与成功提示推送到当前窗口。
fn submit_task_edit(
    target: &TaskEditTarget,
    command: DownloadsCommand,
    kind: EditKind,
    window: &mut Window,
    cx: &mut App,
) {
    // A dialog can outlive its original task state. Authorize the write and
    // decide whether to resume from the same current row.
    let Some(state) = kind.current_state(&target.store, &target.key) else {
        window.push_notification(
            toast::error(
                target
                    .translator
                    .read(cx)
                    .text("errReasonTaskStateConflict"),
            ),
            cx,
        );
        return;
    };
    let was_failed = state == TaskState::Failed;
    let task_id = target.key.task_id().to_owned();
    let port = Arc::clone(&target.port);
    let translator = target.translator.clone();
    let success_notice = match kind {
        EditKind::SetSegments => Some(target.strings.threads_changed.clone()),
        EditKind::ChangeUrl => None,
    };
    let handle = window.window_handle();
    let edit = port.execute(command);
    cx.spawn(async move |cx| {
        let result = match edit.await {
            Ok(_) if was_failed => port
                .execute(DownloadsCommand::Resume { task_id })
                .await
                .map(|_| ())
                .map_err(EditFailure::Resume),
            Ok(_) => Ok(()),
            Err(error) => Err(EditFailure::Edit(error)),
        };
        let notification = match result {
            Ok(()) => success_notice.map(toast::success),
            Err(failure) => {
                let text = translator.read_with(cx, |translator, _| match (&failure, kind) {
                    (EditFailure::Edit(error), EditKind::ChangeUrl) => {
                        change_url_error_text(translator, error)
                    }
                    (EditFailure::Edit(error), EditKind::SetSegments) => {
                        set_segments_error_text(translator, error)
                    }
                    (EditFailure::Resume(error), _) => error_text(translator, error),
                });
                Some(toast::error(text))
            }
        };
        if let Some(notification) = notification
            && let Err(error) = handle.update(cx, |_, window, cx| {
                window.push_notification(notification, cx);
            })
        {
            eprintln!("window closed before the task edit result notice: {error:#}");
        }
    })
    .detach();
}

impl DownloadView {
    /// 唯一选中的本地任务 → 编辑上下文（条件由对话框入口按同一事实源再判）。
    fn single_edit_target(&self, cx: &Context<Self>) -> Option<TaskEditTarget> {
        let selected = self.table_state.read(cx).delegate().selected_keys();
        let [key] = selected.as_slice() else {
            return None;
        };
        Some(TaskEditTarget {
            key: key.clone(),
            store: Rc::clone(self.controller.store()),
            port: Arc::clone(&self.port),
            strings: self.strings.clone(),
            translator: self.translator.clone(),
            categories: self
                .controller
                .categories()
                .visible()
                .filter(|rule| rule.dto.builtin_type.as_deref() != Some("all"))
                .map(|rule| rule.dto.clone())
                .collect(),
            user_agent_presets: fluxdown_protocol::user_agent_presets::from_preference(
                self.controller
                    .preference(fluxdown_protocol::user_agent_presets::PREF_KEY),
            ),
        })
    }

    /// 右键 / 应用菜单「更换链接」。
    pub(crate) fn on_change_selected_url(
        &mut self,
        _: &ChangeSelectedUrl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.single_edit_target(cx) {
            open_change_url_dialog(target, window, cx);
        }
    }

    /// 右键 / 应用菜单「修改线程数」。
    pub(crate) fn on_change_selected_segments(
        &mut self,
        _: &ChangeSelectedSegments,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.single_edit_target(cx) {
            open_change_segments_dialog(target, window, cx);
        }
    }
    /// Unified task editor action.
    pub(crate) fn on_edit_selected_task(
        &mut self,
        _: &EditSelectedTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.single_edit_target(cx) {
            crate::pages::task_properties::open_task_properties(target, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{UrlError, parse_task_segments, validate_new_url};

    #[test]
    fn stale_edit_dialog_cannot_write_or_resume_a_replaced_recording() {
        use super::{EditKind, RowKey, TaskState, TaskStore};
        use crate::model::DownloadTaskView;

        let store = TaskStore::default();
        let key = RowKey::Local("t".into());
        let mut dto: fluxdown_protocol::TaskDto = serde_json::from_value(serde_json::json!({
            "taskId": "t", "url": "https://example.test/live.flv", "fileName": "live.flv",
            "saveDir": "/tmp", "status": 4, "downloadedBytes": 0, "totalBytes": 0, "createdAt": "1"
        }))
        .expect("ordinary failed task");
        store.replace_local(vec![DownloadTaskView::local(&dto, None, false)]);
        let edits = [EditKind::ChangeUrl, EditKind::SetSegments];
        for edit in edits {
            assert_eq!(edit.current_state(&store, &key), Some(TaskState::Failed));
        }
        dto.record_flv = true;
        store.set_local(0, DownloadTaskView::local(&dto, None, false));
        for edit in edits {
            assert_eq!(edit.current_state(&store, &key), None);
        }
    }

    #[test]
    fn segments_input_accepts_zero_to_max_and_rejects_the_rest() {
        assert_eq!(parse_task_segments("0"), Some(0));
        assert_eq!(parse_task_segments(" 16 "), Some(16));
        assert_eq!(parse_task_segments("512"), Some(512));
        // 空串不等同于「自动」：必须显式输入，避免误清已设值。
        for input in ["", "  ", "abc", "-1", "513", "99999999999", "1.5"] {
            assert_eq!(parse_task_segments(input), None, "{input:?}");
        }
    }

    #[test]
    fn new_url_must_be_non_empty_and_a_supported_scheme() {
        let current = "https://a.example/f.bin";
        assert_eq!(validate_new_url(current, ""), Err(UrlError::Invalid));
        assert_eq!(validate_new_url(current, "   "), Err(UrlError::Invalid));
        for url in [
            "sftp://a/f",
            "ed2k://|file|a|1|h|/",
            "magnet:?xt=urn:btih:a",
            "a.com/f",
        ] {
            assert_eq!(
                validate_new_url(current, url),
                Err(UrlError::Unsupported),
                "{url}"
            );
        }
        assert_eq!(
            validate_new_url(current, "  HTTP://b.example/f.bin  "),
            Ok("HTTP://b.example/f.bin".to_owned())
        );
    }

    #[test]
    fn new_url_protocol_class_must_match_current_unless_thunder() {
        assert_eq!(
            validate_new_url("http://a/f", "https://b/f"),
            Ok("https://b/f".to_owned())
        );
        assert_eq!(
            validate_new_url("ftp://a/f", "FTP://b/f"),
            Ok("FTP://b/f".to_owned())
        );
        assert_eq!(
            validate_new_url("http://a/f", "ftp://b/f"),
            Err(UrlError::Mismatch)
        );
        assert_eq!(
            validate_new_url("ftp://a/f", "https://b/f"),
            Err(UrlError::Mismatch)
        );
        // thunder 需解码后才知真实协议，交给引擎判定。
        assert!(validate_new_url("ftp://a/f", "thunder://QUFodHRwOi8v").is_ok());
        // 当前链接本身不可换源（如 BT）：不受支持。
        assert_eq!(
            validate_new_url("magnet:?xt=urn:btih:a", "http://b/f"),
            Err(UrlError::Unsupported)
        );
    }
}
