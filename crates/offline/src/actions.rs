//! 用户动作：新建任务、选择种子、复制来源、删除、取回。
//!
//! 每个动作发出请求前登记「进行中」状态防重复点击；回写前先比对 `account_epoch`，
//! 账号变化后旧请求的结果一律丢弃。

use std::{collections::HashSet, path::PathBuf, sync::Arc};

use fluxdown_protocol::{
    OfflineCreateParams, OfflineFetchResultDto, OfflineSourceDto, OfflineSourceKind,
    OfflineTaskDto, RpcErrorData,
};
use fluxdown_ui_components::{DialogIntent, dialog_footer, dialog_title, toast};
use gpui::{ClickEvent, ClipboardItem, Context, PathPromptOptions, SharedString, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};

use crate::{
    OfflineLink, OfflinePort,
    dialogs::create as create_dialog,
    dialogs::fetch::{self as fetch_dialog, FilesMode},
    model::{
        create::{self, CreateOutcome, CreateSummary},
        errors,
        fetch::{self, FetchSummary},
        source::{LinkSource, analyze, classify, remove_lines},
        text,
        torrent::{self, TorrentError, TorrentFile},
    },
    strings,
    view::{Gate, OfflineView, Refresh, WindowAction},
};

/// 一次提交的结果。
struct Batch {
    /// 云端返回的任务（新建的与已有的），放进列表最前 / 原位更新。
    tasks: Vec<OfflineTaskDto>,
    summary: CreateSummary,
    /// 成功提交（含云端已有）的链接去重键，用来清掉输入框里对应的行。
    done_links: HashSet<String>,
    done_torrents: HashSet<PathBuf>,
    /// 提前结束整批的失败（未登录 / 未开通 / 限流 / 额度用尽 / 云端不可达）。
    stopped_by: Option<RpcErrorData>,
}

impl OfflineView {
    // ───────────────────────── 新建 ─────────────────────────

    pub(crate) fn can_submit(&self) -> bool {
        !self.creating
            && !self.stale
            && self.gate == Gate::Ready
            && (!self.analysis.sources.is_empty() || !self.torrents.is_empty())
    }

    /// 打开新建对话框（草稿保留在页面里，关闭对话框不会丢）。
    pub(crate) fn open_create_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stale || self.gate != Gate::Ready {
            return;
        }
        create_dialog::open(self, window, cx);
    }

    /// 输入与种子都已清空（全部提交成功）时关掉新建对话框；还有没成功的留着让用户处理。
    fn close_create_dialog_if_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .create_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.upgrade().is_some());
        let nothing_left =
            self.input.read(cx).value().trim().is_empty() && self.torrents.is_empty();
        if open && nothing_left && window.has_active_dialog(cx) {
            self.create_dialog = None;
            window.close_dialog(cx);
        }
    }

    pub(crate) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating || self.stale || self.gate != Gate::Ready {
            return;
        }
        // 以提交那一刻的输入为准，不依赖最后一次 Change 事件。
        let text = self.input.read(cx).value().to_string();
        self.analysis = analyze(&text);
        if !self.analysis.invalid.is_empty() {
            self.show_invalid = true;
        }
        if self.analysis.sources.is_empty() && self.torrents.is_empty() {
            cx.notify();
            return;
        }
        self.creating = true;
        self.torrent_notice = None;
        let epoch = self.account_epoch;
        let port = Arc::clone(&self.port);
        let sources = self.analysis.sources.clone();
        let torrents = self.torrents.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let batch = create_all(port, page_jobs(sources, torrents)).await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.finish_create(batch, window, cx);
            }) else {
                // 页面或窗口已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn finish_create(&mut self, batch: Batch, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = false;
        for task in batch.tasks {
            self.list.upsert(task);
        }
        if !batch.done_links.is_empty() {
            let current = self.input.read(cx).value().to_string();
            let rest = remove_lines(&current, &batch.done_links);
            self.analysis = analyze(&rest);
            if self.analysis.invalid.is_empty() {
                self.show_invalid = false;
            }
            // 程序写入不发 Change，上面已手动重算。
            self.input
                .update(cx, |input, cx| input.set_value(rest, window, cx));
        }
        self.torrents
            .retain(|file| !batch.done_torrents.contains(&file.path));
        if !batch.summary.is_empty() {
            let message = self.summary_text(&batch.summary, cx);
            let note = self.toast_for(batch.summary.tone(), message);
            self.toast(note, cx);
        }
        if let Some(error) = batch.stopped_by {
            // 未登录 / 未开通改页面状态；其余失败已在汇总提示里。
            self.apply_failure(&error, Refresh::Poll, cx);
        }
        self.refresh_quota(cx);
        self.list_changed(cx);
        self.close_create_dialog_if_done(window, cx);
        cx.notify();
    }

    fn summary_text(&self, summary: &CreateSummary, cx: &gpui::App) -> SharedString {
        let parts: Vec<String> = summary
            .parts()
            .into_iter()
            .map(|(key, count)| self.with(key, &[("n", &count.to_string())], cx).to_string())
            .collect();
        let separator = self.t(strings::SUMMARY_SEPARATOR, cx);
        let joined = parts.join(separator.as_ref());
        match summary.first_failure {
            Some(reason) => self.with(
                strings::SUMMARY_WITH_REASON,
                &[
                    ("summary", &joined),
                    ("reason", self.t(reason, cx).as_ref()),
                ],
                cx,
            ),
            None => SharedString::from(joined),
        }
    }

    /// 其他入口（新建下载窗口「下载到 → 云端离线下载」）交来的链接：逐条新建，结果在本页所在
    /// 窗口提示并附「查看离线任务」。不动本页输入框与新建对话框，也不占用它们的「提交中」状态。
    pub fn create_links(&mut self, links: Vec<OfflineLink>, cx: &mut Context<Self>) {
        if links.is_empty() {
            return;
        }
        let mut invalid = 0_usize;
        let jobs: Vec<_> = links
            .into_iter()
            .filter_map(|link| {
                let Some(kind) = classify(&link.url) else {
                    invalid += 1;
                    return None;
                };
                let name = link.name.filter(|name| !name.trim().is_empty());
                Some((
                    Done::Nothing,
                    link_params(kind, link.url.trim().to_owned(), name),
                ))
            })
            .collect();
        let epoch = self.account_epoch;
        let port = Arc::clone(&self.port);
        cx.spawn(async move |this, cx| {
            let mut batch = create_all(port, jobs).await;
            for _ in 0..invalid {
                batch
                    .summary
                    .record(CreateOutcome::Failed(strings::ERROR_SOURCE_INVALID));
            }
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.finish_links(batch, cx);
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn finish_links(&mut self, batch: Batch, cx: &mut Context<Self>) {
        // 页面还没加载过（或处于登录 / 套餐提示）时不往列表里塞：进入页面会整页重拉。
        if self.gate == Gate::Ready {
            for task in batch.tasks {
                self.list.upsert(task);
            }
        }
        let summary = &batch.summary;
        if !summary.is_empty() {
            let message = self.summary_text(summary, cx);
            let mut note = self.toast_for(summary.tone(), message);
            if summary.created + summary.instant + summary.existing > 0 {
                note = open_action(
                    note,
                    "offline-view-tasks",
                    self.t(strings::VIEW_TASKS, cx),
                    self.host.open_offline.clone(),
                );
            }
            self.toast(note, cx);
        }
        // 只有未登录 / 未开通改页面状态；其余原因已在汇总提示里，不能把未加载的页面标成加载失败。
        if let Some(error) = batch
            .stopped_by
            .filter(|error| errors::is_signed_out(error) || errors::is_disabled(error))
        {
            self.apply_failure(&error, Refresh::Poll, cx);
        }
        self.refresh_quota(cx);
        self.list_changed(cx);
        cx.notify();
    }

    // ───────────────────────── 种子文件 ─────────────────────────

    pub(crate) fn pick_torrent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking_torrent {
            return;
        }
        self.picking_torrent = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => Vec::new(),
                Ok(Err(error)) => {
                    log::warn!("offline torrent picker failed: {error:#}");
                    Vec::new()
                }
                Err(_) => {
                    log::debug!("offline torrent picker closed without a result");
                    Vec::new()
                }
            };
            let (torrent_paths, ignored): (Vec<PathBuf>, Vec<PathBuf>) = paths
                .into_iter()
                .partition(|path| torrent::is_torrent_path(path));
            let executor = cx.background_executor().clone();
            let reads: Vec<_> = torrent_paths
                .into_iter()
                .map(|path| {
                    executor.spawn(async move {
                        let result = torrent::read(&path);
                        (path, result)
                    })
                })
                .collect();
            let mut results = Vec::with_capacity(reads.len());
            for read in reads {
                results.push(read.await);
            }
            let Ok(()) = this.update(cx, |this, cx| {
                this.picking_torrent = false;
                this.add_torrents(results, !ignored.is_empty(), cx);
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn add_torrents(
        &mut self,
        results: Vec<(PathBuf, Result<TorrentFile, TorrentError>)>,
        ignored_other_files: bool,
        cx: &mut Context<Self>,
    ) {
        let mut notice: Option<SharedString> = None;
        for (path, result) in results {
            match result {
                Ok(file) => {
                    if !self.torrents.iter().any(|known| known.path == file.path) {
                        self.torrents.push(file);
                    }
                }
                Err(error) => {
                    let name = torrent::display_name(&path);
                    let key = match error {
                        TorrentError::TooLarge => strings::TORRENT_TOO_LARGE,
                        TorrentError::Empty | TorrentError::Unreadable => {
                            strings::TORRENT_UNREADABLE
                        }
                    };
                    // 只展示第一条问题，避免一次选很多坏文件时刷屏。
                    notice.get_or_insert_with(|| self.with(key, &[("name", &name)], cx));
                }
            }
        }
        if notice.is_none() && ignored_other_files {
            notice = Some(self.t(strings::TORRENT_IGNORED, cx));
        }
        self.torrent_notice = notice;
        cx.notify();
    }

    pub(crate) fn remove_torrent(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.torrents.len() && !self.creating {
            self.torrents.remove(index);
            self.torrent_notice = None;
            cx.notify();
        }
    }

    // ───────────────────────── 行操作 ─────────────────────────

    pub(crate) fn copy_source(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let Some(url) = self
            .list
            .find(task_id)
            .and_then(|task| task.source.url.clone())
            .filter(|url| !url.is_empty())
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        let message = self.t(strings::COPIED, cx);
        self.toast(toast::success(message), cx);
    }

    pub(crate) fn confirm_delete(
        &mut self,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stale || self.deleting.contains(task_id) {
            return;
        }
        let Some(task) = self.list.find(task_id) else {
            return;
        };
        let name = text::task_title(&task.name, task.source.url.as_deref());
        let title = self.t(strings::DELETE_TITLE, cx);
        let description = self.with(strings::DELETE_BODY, &[("name", &name)], cx);
        let cancel = self.t(strings::CANCEL, cx);
        let confirm = self.t(strings::DELETE, cx);
        let view = cx.weak_entity();
        let task_id = task_id.to_owned();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            let task_id = task_id.clone();
            alert
                .title(dialog_title(title.clone(), cx))
                .description(description.clone())
                .footer(dialog_footer(
                    Some(cancel.clone()),
                    confirm.clone(),
                    DialogIntent::Destructive,
                    cx,
                ))
                .on_ok(move |_, _, cx| {
                    // 页面已释放或此刻不能删除时，确认框不能报告成功。
                    view.update(cx, |this, cx| {
                        if this.stale || this.deleting.contains(&task_id) {
                            return false;
                        }
                        this.delete(task_id.clone(), cx);
                        true
                    })
                    .unwrap_or(false)
                })
        });
    }

    fn delete(&mut self, task_id: String, cx: &mut Context<Self>) {
        self.deleting.insert(task_id.clone());
        let epoch = self.account_epoch;
        let future = self.port.delete(task_id.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.deleting.remove(&task_id);
                match result {
                    Ok(()) => {
                        this.list.remove(&task_id);
                        this.list_changed(cx);
                        let message = this.t(strings::DELETED, cx);
                        this.toast(toast::success(message), cx);
                        this.refresh_quota(cx);
                    }
                    Err(error) => this.report_failure(&task_id, &error, cx),
                }
                cx.notify();
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    /// 单个任务上的请求失败：任务已不存在则从列表移除并提示；其余按原因提示。
    pub(crate) fn report_failure(
        &mut self,
        task_id: &str,
        error: &RpcErrorData,
        cx: &mut Context<Self>,
    ) {
        if errors::is_not_found(error) {
            self.list.remove(task_id);
            self.list_changed(cx);
            let message = self.t(strings::ERROR_NOT_FOUND, cx);
            self.toast(toast::info(message), cx);
            cx.notify();
        } else {
            self.apply_failure(error, Refresh::Manual, cx);
        }
    }

    // ───────────────────────── 取回 / 详情 ─────────────────────────

    /// 拉任务详情（带文件清单），再按模式处理：取回（单文件直接取回，多文件开对话框）或查看详情。
    pub(crate) fn open_files(
        &mut self,
        task_id: String,
        mode: FilesMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stale || !self.fetching.insert(task_id.clone()) {
            return;
        }
        let epoch = self.account_epoch;
        let future = self.port.get(task_id.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.fetching.remove(&task_id);
                match result {
                    Ok(task) => this.show_files(task, mode, window, cx),
                    Err(error) => this.report_failure(&task_id, &error, cx),
                }
                cx.notify();
            }) else {
                // 页面或窗口已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn show_files(
        &mut self,
        task: OfflineTaskDto,
        mode: FilesMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = fetch::file_rows(&task.files);
        self.list.upsert(task.clone());
        self.list_changed(cx);
        if mode == FilesMode::Fetch {
            if rows.is_empty() {
                let message = self.t(strings::NO_FILES, cx);
                self.toast(toast::info(message), cx);
                return;
            }
            if rows.iter().all(|row| !row.selectable()) {
                let message = self.t(strings::ERROR_NOT_READY, cx);
                self.toast(toast::info(message), cx);
                return;
            }
            if rows.len() == 1 {
                let params = fetch::fetch_params(&task.id, &rows, &fetch::select_all(&rows), None);
                self.run_quick_fetch(task.id, params, cx);
                return;
            }
        }
        fetch_dialog::open(
            fetch_dialog::Init {
                view: cx.weak_entity(),
                translator: self.translator.clone(),
                port: Arc::clone(&self.port),
                task_id: task.id.clone(),
                title: text::task_title(&task.name, task.source.url.as_deref()),
                rows,
                mode,
            },
            window,
            cx,
        );
    }

    /// 单文件任务：按默认保存目录直接取回。
    fn run_quick_fetch(
        &mut self,
        task_id: String,
        params: fluxdown_protocol::OfflineFetchParams,
        cx: &mut Context<Self>,
    ) {
        self.fetching.insert(task_id.clone());
        let epoch = self.account_epoch;
        let future = self.port.fetch(params);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch != epoch {
                    return;
                }
                this.fetching.remove(&task_id);
                if let Err(key) = this.finish_fetch(&task_id, result, cx) {
                    let message = this.t(key, cx);
                    this.toast(toast::error(message), cx);
                }
                cx.notify();
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    /// 处理取回结果。请求成功（含部分失败）时弹汇总提示并返回 `Ok`；
    /// 整个请求失败或一个文件也没建出来时不弹提示，返回失败原因的文案键，由调用方展示。
    pub(crate) fn finish_fetch(
        &mut self,
        task_id: &str,
        result: Result<OfflineFetchResultDto, RpcErrorData>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        match result {
            Ok(result) => {
                let summary = fetch::fetch_summary(&result);
                if summary.all_failed() {
                    return Err(summary.failure_key().unwrap_or(strings::ACTION_FAILED));
                }
                let note = self.fetch_toast(&summary, cx);
                self.toast(note, cx);
                // 「已取回 n」徽标随之变化。
                self.start_refresh(Refresh::Poll, cx);
                Ok(())
            }
            Err(error) => {
                if errors::is_not_found(&error) {
                    self.list.remove(task_id);
                    self.list_changed(cx);
                } else if errors::is_signed_out(&error) || errors::is_disabled(&error) {
                    self.apply_failure(&error, Refresh::Poll, cx);
                }
                cx.notify();
                Err(errors::error_key(&error))
            }
        }
    }

    fn fetch_toast(&self, summary: &FetchSummary, cx: &gpui::App) -> Notification {
        let count = |key: &str, n: usize| self.with(key, &[("n", &n.to_string())], cx).to_string();
        let mut parts = Vec::new();
        if summary.started > 0 {
            parts.push(count(strings::FETCH_STARTED, summary.started));
        }
        if summary.existing > 0 {
            parts.push(count(strings::FETCH_EXISTING, summary.existing as usize));
        }
        if summary.failed > 0 {
            parts.push(count(strings::FETCH_FAILED, summary.failed as usize));
        }
        let separator = self.t(strings::SUMMARY_SEPARATOR, cx);
        let joined = parts.join(separator.as_ref());
        let message = match summary.failure_key() {
            Some(reason) => self.with(
                strings::SUMMARY_WITH_REASON,
                &[
                    ("summary", &joined),
                    ("reason", self.t(reason, cx).as_ref()),
                ],
                cx,
            ),
            None => SharedString::from(joined),
        };
        let note = if summary.failed > 0 {
            toast::warning(message)
        } else {
            toast::success(message)
        };
        if summary.started == 0 && summary.existing == 0 {
            return note;
        }
        open_action(
            note,
            "offline-view-downloads",
            self.t(strings::VIEW_DOWNLOADS, cx),
            self.host.open_downloads.clone(),
        )
    }
}

/// 给提示挂一个跳转按钮：点按钮先收起这条提示，再跳转。
fn open_action(
    note: Notification,
    id: &'static str,
    label: SharedString,
    open: WindowAction,
) -> Notification {
    note.action(move |_, _, cx| {
        let open = open.clone();
        Button::new(id).label(label.clone()).on_click(cx.listener(
            move |note, _: &ClickEvent, window, cx| {
                note.dismiss(window, cx);
                open(window, cx);
            },
        ))
    })
}

fn link_params(kind: OfflineSourceKind, url: String, name: Option<String>) -> OfflineCreateParams {
    OfflineCreateParams {
        source: OfflineSourceDto {
            kind,
            url: Some(url),
            torrent_base64: None,
        },
        name,
    }
}

/// 本页输入：先链接后种子，保持输入顺序。
fn page_jobs(
    sources: Vec<LinkSource>,
    torrents: Vec<TorrentFile>,
) -> Vec<(Done, OfflineCreateParams)> {
    let links = sources.into_iter().map(|source| {
        (
            Done::Link(source.key),
            link_params(source.kind, source.url, None),
        )
    });
    let files = torrents.into_iter().map(|file| {
        let params = OfflineCreateParams {
            source: OfflineSourceDto {
                kind: OfflineSourceKind::Torrent,
                url: None,
                torrent_base64: Some(file.base64),
            },
            name: None,
        };
        (Done::Torrent(file.path), params)
    });
    links.chain(files).collect()
}

/// 逐条新建，按给定顺序一条条请求（不并发，避免撞限流）。
async fn create_all(port: Arc<dyn OfflinePort>, jobs: Vec<(Done, OfflineCreateParams)>) -> Batch {
    let mut batch = Batch {
        tasks: Vec::new(),
        summary: CreateSummary::default(),
        done_links: HashSet::new(),
        done_torrents: HashSet::new(),
        stopped_by: None,
    };
    for (done, params) in jobs {
        match port.create(params).await {
            Ok(result) => {
                batch.summary.record(create::outcome_of(&result));
                batch.tasks.push(result.task);
                match done {
                    Done::Link(key) => {
                        batch.done_links.insert(key);
                    }
                    Done::Torrent(path) => {
                        batch.done_torrents.insert(path);
                    }
                    Done::Nothing => {}
                }
            }
            Err(error) => {
                batch.summary.record(create::failure_of(&error));
                if errors::stops_batch(&error) {
                    batch.stopped_by = Some(error);
                    break;
                }
            }
        }
    }
    batch
}

/// 成功后要从输入里清掉的东西。
enum Done {
    Link(String),
    Torrent(PathBuf),
    /// 来自其他入口，本页输入里没有对应内容。
    Nothing,
}
