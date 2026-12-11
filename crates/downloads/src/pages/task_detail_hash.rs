//! 任务详情的文件哈希及事后核对。摘要和历史比对来自持久化任务行；只有本次主机回执
//! 可以确认本次核对的结果。停靠面板与独立窗口共用在途标记，不共用输入或本次结果。

use std::{collections::HashMap, time::Duration};

use fluxdown_protocol::{
    ApplicationErrorCode, ErrorReason, HASH_ALGORITHMS, RpcErrorData, TaskHashResult,
};
use fluxdown_ui_components::toast;
use fluxdown_ui_components::{
    ControlExt as _, FluxIcon, IconControlExt as _, field_hint, tabular_numbers, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AnyElement, AnyWindowHandle, App, AppContext as _, ClipboardItem, Context, Entity,
    EntityId, Global, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{
    Disableable as _, Icon, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    v_flex,
};

use crate::{
    controller::{DownloadsCommand, DownloadsResult},
    model::{
        DownloadTaskView, RowKey, TaskSource, TaskState,
        file_hash::{
            DEFAULT_HASH_ALGORITHM, expected_hash_length, file_hash_algorithm,
            file_hash_matches_checksum, hash_algorithm_label, is_expected_hash,
        },
    },
    strings::error_text,
};

use super::{TaskDetailView, detail_row};

/// 本进程在途的文件哈希请求（任务 id）。放在全局而不是视图里：停靠面板切换任务再切回、
/// 停靠面板与独立任务窗口之间都能看到同一任务仍在计算（与 Web 模块级在途集合同义）。
/// 只记本进程发起的请求，daemon 自发的「下载完成后计算」不在其中。
#[derive(Default)]
struct FileHashInflight(HashMap<String, EntityId>);

impl Global for FileHashInflight {}

fn file_hash_inflight(cx: &App, task_id: &str) -> bool {
    cx.try_global::<FileHashInflight>()
        .is_some_and(|inflight| inflight.0.contains_key(task_id))
}

pub(super) type FileHashVerification = Result<VerifiedFileHash, SharedString>;

pub(super) struct VerifiedFileHash {
    file_hash: String,
    matches: bool,
}

impl VerifiedFileHash {
    fn from_result(result: TaskHashResult) -> Option<Self> {
        Some(Self {
            file_hash: result.file_hash,
            matches: result.matches?,
        })
    }

    fn verdict_for(&self, recorded: &str) -> Option<bool> {
        // The row event and RPC response can reach the view in either order.
        (self.file_hash == recorded).then_some(self.matches)
    }
}

impl TaskDetailView {
    /// 在途集合变化时重绘（渲染读全局，须由观察者通知）。
    pub(super) fn observe_file_hash_inflight(cx: &mut Context<Self>) {
        cx.observe_global::<FileHashInflight>(|this, cx| {
            let owner = cx
                .global::<FileHashInflight>()
                .0
                .get(&this.task_id)
                .copied();
            if owner.is_some_and(|owner| owner != cx.entity_id()) {
                this.file_hash_pending = false;
                this.invalidate_file_hash_verification();
            }
            cx.notify();
        })
        .detach();
    }

    pub(super) fn new_hash_expected_input(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.invalidate_file_hash_verification();
                this.file_hash_pending = false;
                this.schedule_auto_file_hash(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.verify_file_hash(cx),
            _ => {}
        })
        .detach();
        input
    }

    pub(super) fn invalidate_file_hash_verification(&mut self) {
        self.file_hash_generation = self.file_hash_generation.wrapping_add(1);
        self.file_hash_verification = None;
    }

    pub(super) fn file_hash_is_directory(&self) -> bool {
        self.current_dto().is_some_and(|dto| dto.is_directory)
    }

    /// 任务切换或行内 `fileHash` 算法变化时重置算法选择；随后检查是否需要「打开即计算」。
    pub(super) fn sync_file_hash(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.store.get(&RowKey::Local(self.task_id.clone())) else {
            return;
        };
        let stored = row.file_hash.clone();
        let completion = file_hash_computable(&row).then_some(row.completed_at_secs);
        drop(row);
        if self.file_hash_completion != completion {
            self.file_hash_completion = completion;
            // A progress event can report completion before its persisted timestamp arrives.
            self.file_hash_pending = false;
            self.invalidate_file_hash_verification();
        }
        let task_changed = self.file_hash_task.as_deref() != Some(self.task_id.as_str());
        if task_changed {
            self.file_hash_copied = 0;
        }
        let noted = self.file_hash_noted.as_deref().unwrap_or("");
        if task_changed
            || (self.file_hash_expected.read(cx).value().trim().is_empty()
                && file_hash_algorithm(noted) != file_hash_algorithm(&stored))
        {
            self.file_hash_algorithm = file_hash_algorithm(&stored)
                .unwrap_or(DEFAULT_HASH_ALGORITHM)
                .to_owned();
        }
        if self.file_hash_noted.as_deref() != Some(stored.as_str()) {
            self.file_hash_noted = Some(stored);
        }
        if task_changed {
            self.file_hash_task = Some(self.task_id.clone());
        }
        self.schedule_auto_file_hash(cx);
    }

    /// 打开即计算：可计算且尚无任何记录的任务，停留 [`AUTO_FILE_HASH_DELAY`] 后仍是当前任务
    /// 才发起。每次打开最多发起一次。等待期间行内已显示「计算中」，不先闪一下「计算」按钮。
    fn schedule_auto_file_hash(&mut self, cx: &mut Context<Self>) {
        if file_hash_inflight(cx, &self.task_id)
            || self.file_hash_pending
            || self.file_hash_auto_started
            || self.file_hash_is_directory()
            || !self.file_hash_expected.read(cx).value().trim().is_empty()
        {
            return;
        }
        let Some(row) = self.store.get(&RowKey::Local(self.task_id.clone())) else {
            return;
        };
        let eligible = file_hash_computable(&row) && row.file_hash.is_empty();
        drop(row);
        if !eligible {
            return;
        }
        self.file_hash_pending = true;
        let task_id = self.task_id.clone();
        let generation = self.file_hash_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTO_FILE_HASH_DELAY).await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.task_id != task_id
                    || this.file_hash_generation != generation
                    || !this.file_hash_pending
                {
                    return;
                }
                this.file_hash_pending = false;
                if this.stored_file_hash().is_empty() {
                    this.file_hash_auto_started = true;
                    this.compute_file_hash(None, None, cx);
                }
                cx.notify();
            }) else {
                // 视图已释放（详情已关闭）：不再计算。
                return;
            };
        })
        .detach();
    }

    pub(super) fn render_file_hash_row(
        &self,
        row: &DownloadTaskView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        // 打开即计算的停留期同样显示「计算中」。
        let inflight = self.file_hash_pending || file_hash_inflight(cx, &self.task_id);
        // 只在下拉选中的算法就是记录的算法时显示摘要：下拉同时充当摘要的标签。
        let recorded = row.file_hash.as_str();
        let digest = (file_hash_algorithm(recorded) == Some(self.file_hash_algorithm.as_str()))
            .then(|| recorded.split_once('=').map(|(_, hex)| hex.trim()))
            .flatten()
            .filter(|hex| !hex.is_empty());

        let label = self.file_hash_algorithm_menu(inflight || row.file_missing, cx);
        let value = if inflight {
            div()
                .text_color(tokens.colors.muted_foreground)
                .child(self.t(cx, "fileHashComputing"))
                .into_any_element()
        } else if let Some(hex) = digest {
            let checksum = self
                .current_dto()
                .map(|dto| dto.checksum.as_str())
                .unwrap_or("");
            let matched = (self.file_hash_expected.read(cx).value().trim().is_empty()
                && !row.file_missing)
                .then(|| file_hash_matches_checksum(recorded, checksum))
                .flatten();
            let full = SharedString::from(hex.to_owned());
            let tip = full.clone();
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(tokens.spacing.sm)
                .child(
                    div()
                        .id("detail-file-hash-digest")
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis_middle()
                        .font_family(tokens.typography.mono.clone())
                        .font_features(tabular_numbers())
                        .tooltip(move |window, cx| tooltip_view(tip.clone(), window, cx))
                        .child(full.clone()),
                )
                .when_some(matched, |this, matched| {
                    let (icon, color, tip) = if matched {
                        (
                            FluxIcon::CircleCheck,
                            extended.colors.success,
                            self.t(cx, "fileHashRecordedMatch"),
                        )
                    } else {
                        (
                            FluxIcon::CircleAlert,
                            tokens.colors.destructive,
                            self.t(cx, "fileHashRecordedMismatch"),
                        )
                    };
                    this.child(
                        div()
                            .id("detail-file-hash-match")
                            .flex_none()
                            .tooltip(move |window, cx| tooltip_view(tip.clone(), window, cx))
                            .child(Icon::new(icon).size(extended.icon.sm).text_color(color)),
                    )
                })
                .child(self.file_hash_copy_button(full, cx))
                .into_any_element()
        } else if row.file_missing {
            div()
                .text_color(tokens.colors.muted_foreground)
                .child(self.t(cx, "fileHashNotComputed"))
                .into_any_element()
        } else {
            Button::new("detail-file-hash-compute")
                .outline()
                .control(cx)
                .label(self.t(cx, "fileHashCompute"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.compute_file_hash(None, Some(window.window_handle()), cx);
                }))
                .into_any_element()
        };
        v_flex()
            .child(detail_row(label, value, cx))
            .child(self.render_file_hash_verification(row, inflight, cx))
            .into_any_element()
    }

    fn render_file_hash_verification(
        &self,
        row: &DownloadTaskView,
        inflight: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expected = self.file_hash_expected.read(cx).value();
        let expected = expected.trim();
        let algorithm = self.file_hash_algorithm.as_str();
        let valid = is_expected_hash(algorithm, expected);
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let spacing = tokens.spacing.sm;
        let muted = tokens.colors.muted_foreground;
        let destructive = theme.tokens().colors.destructive;
        let success = theme.extended().colors.success;
        let body = h_flex()
            .gap(spacing)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.file_hash_expected)
                        .control(cx)
                        .w_full()
                        .disabled(row.file_missing),
                ),
            )
            .child(
                Button::new("detail-file-hash-verify")
                    .outline()
                    .control(cx)
                    .label(self.t(cx, "fileHashVerify"))
                    .disabled(!valid || inflight || row.file_missing)
                    .on_click(cx.listener(|this, _, _, cx| this.verify_file_hash(cx))),
            );
        let status = if row.file_missing {
            Some((self.t(cx, "fileHashVerificationUnavailable"), destructive))
        } else if !expected.is_empty()
            && !valid
            && let Some(length) = expected_hash_length(algorithm)
        {
            let hint = self.translator.read(cx).text_with(
                "fileHashExpectedInvalid",
                &[("length", &length.to_string())],
            );
            Some((hint.into(), muted))
        } else if !inflight {
            match &self.file_hash_verification {
                Some(Ok(verified)) => verified.verdict_for(&row.file_hash).map(|matches| {
                    if matches {
                        (self.t(cx, "fileHashMatch"), success)
                    } else {
                        (self.t(cx, "fileHashMismatch"), destructive)
                    }
                }),
                Some(Err(error)) => Some((error.clone(), destructive)),
                None => None,
            }
        } else {
            None
        };
        detail_row(
            self.t(cx, "fileHashExpected"),
            v_flex()
                .child(body)
                .when_some(status, |this, (label, color)| {
                    this.child(field_hint(label, cx).text_color(color))
                }),
            cx,
        )
        .into_any_element()
    }

    fn file_hash_copy_button(&self, hex: SharedString, cx: &mut Context<Self>) -> Button {
        let copied = self.file_hash_copied != 0;
        let success = active_theme(cx).extended().colors.success;
        let tooltip = self.t(
            cx,
            if copied {
                "fileHashCopied"
            } else {
                "fileHashCopy"
            },
        );
        Button::new("detail-file-hash-copy")
            .ghost()
            .control_icon(cx)
            .icon(if copied {
                FluxIcon::Check
            } else {
                FluxIcon::Copy
            })
            .when(copied, |this| this.text_color(success))
            .tooltip(tooltip)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.copy_file_hash(&hex, cx);
            }))
    }

    /// 标签位的算法下拉：ghost 样式、三级文字色，左缘用负外边距抵消内边距，与其它行标签文字
    /// 对齐。计算中或文件已丢失时只读；切到尚无记录的算法即开始计算（只存一份哈希，切回
    /// 原算法同样重算）。
    fn file_hash_algorithm_menu(&self, disabled: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let pad = theme.tokens().spacing.xs;
        let tertiary = theme.extended().colors.text_tertiary;
        let current = self.file_hash_algorithm.clone();
        let label = SharedString::from(hash_algorithm_label(&current));
        let this = cx.weak_entity();
        let options: Vec<(SharedString, SharedString)> = HASH_ALGORITHMS
            .iter()
            .map(|algo| {
                (
                    SharedString::from(*algo),
                    SharedString::from(hash_algorithm_label(algo)),
                )
            })
            .collect();
        Button::new("detail-file-hash-algorithm")
            .ghost()
            .control(cx)
            .px(pad)
            .ml(-pad)
            .text_color(tertiary)
            .tooltip(self.t(cx, "hashAlgorithm"))
            .disabled(disabled)
            .label(label)
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                options.iter().fold(menu, |menu, (value, label)| {
                    let checked = value.as_ref() == current.as_str();
                    let this = this.clone();
                    let value = value.clone();
                    menu.item(PopupMenuItem::new(label.clone()).checked(checked).on_click(
                        move |_, window, cx| {
                            let Ok(()) = this.update(cx, |this, cx| {
                                if this.file_hash_algorithm.as_str() == value.as_ref() {
                                    return;
                                }
                                this.file_hash_algorithm = value.to_string();
                                this.invalidate_file_hash_verification();
                                cx.notify();
                                let recorded = this.stored_file_hash();
                                if this.file_hash_expected.read(cx).value().trim().is_empty()
                                    && file_hash_algorithm(&recorded) != Some(value.as_ref())
                                {
                                    this.compute_file_hash(None, Some(window.window_handle()), cx);
                                }
                            }) else {
                                // 视图已释放，结束这次选择。
                                return;
                            };
                        },
                    ))
                })
            })
            .into_any_element()
    }

    fn copy_file_hash(&mut self, hex: &str, cx: &mut Context<Self>) {
        if hex.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(hex.to_owned()));
        self.flash_copied(cx, |this| &mut this.file_hash_copied);
    }

    fn verify_file_hash(&mut self, cx: &mut Context<Self>) {
        let value = self.file_hash_expected.read(cx).value();
        let hex = value.trim();
        if is_expected_hash(&self.file_hash_algorithm, hex) {
            self.compute_file_hash(Some(hex.to_owned()), None, cx);
        }
    }

    /// Automatic calculation is quiet; manual calculation can notify. Verification is inline.
    fn compute_file_hash(
        &mut self,
        expected_hex: Option<String>,
        notify: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        if file_hash_inflight(cx, &self.task_id) {
            return;
        }
        let Some(row) = self.store.get(&RowKey::Local(self.task_id.clone())) else {
            return;
        };
        if !file_hash_computable(&row) || self.file_hash_is_directory() {
            return;
        }
        let task_id = self.task_id.clone();
        let name = row.name.clone();
        drop(row);
        let algorithm = if HASH_ALGORITHMS.contains(&self.file_hash_algorithm.as_str()) {
            self.file_hash_algorithm.clone()
        } else {
            DEFAULT_HASH_ALGORITHM.to_owned()
        };
        self.invalidate_file_hash_verification();
        let generation = self.file_hash_generation;
        let verifying = expected_hex.is_some();
        let entity_id = cx.entity_id();
        cx.default_global::<FileHashInflight>()
            .0
            .insert(task_id.clone(), entity_id);

        let future = self.port.execute(DownloadsCommand::HashTask {
            task_id: task_id.clone(),
            algorithm,
            expected_hex,
        });
        let translator = self.translator.clone();
        cx.spawn(async move |this, cx| {
            let result = future.await;
            // TaskChanged supplies the row; the response only supplies this verification's verdict.
            // 视图已释放（详情已关闭）也要撤掉在途标记，其它详情视图随全局通知重绘。
            cx.update(|cx| {
                cx.default_global::<FileHashInflight>().0.remove(&task_id);
            });
            if verifying {
                let Ok(()) = this.update(cx, |this, cx| {
                    if this.file_hash_generation != generation {
                        return;
                    }
                    let translator = translator.read(cx);
                    let unavailable = || {
                        SharedString::from(
                            translator
                                .text("fileHashVerificationUnavailable")
                                .to_owned(),
                        )
                    };
                    this.file_hash_verification = Some(match result {
                        Ok(DownloadsResult::TaskHash(result)) => {
                            VerifiedFileHash::from_result(result).ok_or_else(unavailable)
                        }
                        Err(error) => Err(hash_failure_text(translator, &name, &error).0),
                        Ok(_) => Err(unavailable()),
                    });
                    cx.notify();
                }) else {
                    // The verification's detail view has closed.
                    return;
                };
                return;
            }
            let Some(handle) = notify else {
                return;
            };
            if let Some(notification) = hash_notification(&translator, &name, &result, cx)
                && let Err(error) = handle.update(cx, |_, window, cx| {
                    window.push_notification(notification, cx);
                })
            {
                eprintln!("window closed before the file hash result: {error:#}");
            }
        })
        .detach();
    }

    fn stored_file_hash(&self) -> String {
        self.store
            .get(&RowKey::Local(self.task_id.clone()))
            .map(|row| row.file_hash.clone())
            .unwrap_or_default()
    }
}

/// 打开详情后停留多久才自动计算：方向键浏览列表时每行停留远短于此，不会逐行读盘。
const AUTO_FILE_HASH_DELAY: Duration = Duration::from_millis(600);

/// 可计算哈希：本机引擎、已完成、文件仍在。
fn file_hash_computable(row: &DownloadTaskView) -> bool {
    row.source == TaskSource::Local && row.state == TaskState::Completed && !row.file_missing
}

fn hash_notification(
    translator: &gpui::Entity<Translator>,
    name: &str,
    result: &Result<DownloadsResult, RpcErrorData>,
    cx: &gpui::AsyncApp,
) -> Option<Notification> {
    let failed = match result {
        Ok(DownloadsResult::TaskHash(_)) => return None,
        Ok(_) => RpcErrorData::new(ApplicationErrorCode::Internal, false),
        Err(error) => error.clone(),
    };
    Some(translator.read_with(cx, |translator, _| {
        hash_failure_notice(translator, name, &failed)
    }))
}

fn hash_failure_notice(translator: &Translator, name: &str, error: &RpcErrorData) -> Notification {
    let (text, busy) = hash_failure_text(translator, name, error);
    if busy {
        toast::warning(text)
    } else {
        toast::error(text)
    }
}

fn hash_failure_text(
    translator: &Translator,
    name: &str,
    error: &RpcErrorData,
) -> (SharedString, bool) {
    if error.code == ApplicationErrorCode::Conflict {
        if error.reason == Some(ErrorReason::TaskStateConflict) {
            return (
                translator
                    .text_with("fileHashChanged", &[("name", name)])
                    .into(),
                false,
            );
        }
        if error.reason.is_none() {
            return (
                translator
                    .text_with("fileHashBusy", &[("name", name)])
                    .into(),
                true,
            );
        }
    }
    let detail = error_text(translator, error);
    (
        translator
            .text_with(
                "fileHashFailed",
                &[("name", name), ("error", detail.as_str())],
            )
            .into(),
        false,
    )
}

#[cfg(test)]
mod tests {
    use std::{
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use fluxdown_protocol::TaskDto;
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{AppContext as _, TestApp, TestAppWindow};

    use crate::{
        controller::{DownloadsCommand, DownloadsPort, DownloadsResult, PortFuture},
        model::{DownloadTaskView, TaskStore},
    };

    use super::{AUTO_FILE_HASH_DELAY, TaskDetailView, TaskHashResult, VerifiedFileHash};

    #[derive(Default)]
    struct HashCounter(AtomicUsize);

    impl DownloadsPort for HashCounter {
        fn execute(&self, command: DownloadsCommand) -> PortFuture<DownloadsResult> {
            if let DownloadsCommand::HashTask {
                task_id,
                expected_hex,
                ..
            } = command
            {
                assert_eq!(task_id, "report");
                assert!(expected_hex.is_none());
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            Box::pin(async { Ok(DownloadsResult::Unit) })
        }
    }

    fn completed_task() -> TaskDto {
        serde_json::from_value(serde_json::json!({
            "taskId": "report", "url": "https://example.test/report.pdf",
            "fileName": "report.pdf", "saveDir": "/downloads", "status": 3,
            "downloadedBytes": 1, "totalBytes": 1, "createdAt": "1",
            "queueId": "main", "checksum": ""
        }))
        .expect("completed task with no timestamp yet")
    }

    fn open_hash_detail(
        task: &TaskDto,
    ) -> (
        TestApp,
        TestAppWindow<TaskDetailView>,
        Rc<TaskStore>,
        Arc<HashCounter>,
    ) {
        let store = Rc::new(TaskStore::default());
        store.replace_local(vec![DownloadTaskView::local(task, None, false)]);
        let port = Arc::new(HashCounter::default());
        let mut app = TestApp::new();
        let translator = app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            let catalog = I18nCatalog::load_embedded().expect("catalog");
            cx.new(|_| catalog.translator("en"))
        });
        let win = app.open_window(|window, cx| {
            TaskDetailView::new_docked(
                translator,
                task.task_id.clone(),
                store.clone(),
                port.clone(),
                Default::default(),
                window,
                cx,
            )
        });
        app.run_until_parked();
        (app, win, store, port)
    }

    #[test]
    fn completion_timestamp_reschedules_the_pending_automatic_hash() {
        let mut task = completed_task();
        let (mut app, mut win, store, port) = open_hash_detail(&task);
        app.advance_clock(AUTO_FILE_HASH_DELAY / 2);
        task.completed_at = "2".to_owned();
        store.replace_local(vec![DownloadTaskView::local(&task, None, false)]);
        win.update(|view, _, cx| view.sync_file_hash(cx));
        app.run_until_parked();

        app.advance_clock(AUTO_FILE_HASH_DELAY / 2);
        app.run_until_parked();
        assert_eq!(
            port.0.load(Ordering::Relaxed),
            0,
            "the old timer was invalidated"
        );
        app.advance_clock(AUTO_FILE_HASH_DELAY / 2);
        app.run_until_parked();
        assert_eq!(port.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn clearing_the_expected_digest_reschedules_only_an_unstarted_automatic_hash() {
        let (mut app, mut win, _, port) = open_hash_detail(&completed_task());
        let edit = |win: &mut TestAppWindow<TaskDetailView>, value: &'static str| {
            win.update(|view, window, cx| {
                view.file_hash_expected
                    .update(cx, |input, cx| input.replace_all(value, window, cx));
            });
        };

        app.advance_clock(AUTO_FILE_HASH_DELAY / 2);
        edit(&mut win, "a");
        app.run_until_parked();
        app.advance_clock(AUTO_FILE_HASH_DELAY / 4);
        edit(&mut win, "");
        app.run_until_parked();
        app.advance_clock(AUTO_FILE_HASH_DELAY / 4);
        app.run_until_parked();
        assert_eq!(port.0.load(Ordering::Relaxed), 0, "old timer must not fire");

        app.advance_clock(AUTO_FILE_HASH_DELAY * 3 / 4);
        app.run_until_parked();
        assert_eq!(port.0.load(Ordering::Relaxed), 1);

        // The port deliberately leaves the persisted hash empty. Edits after
        // a real attempt must not cause another automatic request.
        edit(&mut win, "b");
        edit(&mut win, "");
        app.run_until_parked();
        app.advance_clock(AUTO_FILE_HASH_DELAY);
        app.run_until_parked();
        assert_eq!(port.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn file_hash_verdict_only_appears_for_the_digest_returned_by_verification() {
        let verified = format!("sha256={}", "ab".repeat(32));
        let previous = format!("sha256={}", "cd".repeat(32));
        let replacement = format!("sha256={}", "ef".repeat(32));
        for matches in [true, false] {
            let verdict = VerifiedFileHash::from_result(TaskHashResult {
                file_hash: verified.clone(),
                matches: Some(matches),
            })
            .expect("verification verdict");

            // Whether the verification's row event has arrived before or after
            // the response, a verdict only belongs to the exact digest it verified.
            assert_eq!(verdict.verdict_for(&previous), None);
            assert_eq!(verdict.verdict_for(&verified), Some(matches));
            assert_eq!(verdict.verdict_for(&replacement), None);
        }
    }
}
