//! 多选与批量操作：勾选、修饰键点击（Cmd/Ctrl 切换、Shift 区间）、全选 / 清空，批量删除与
//! 批量复制来源链接。选择只覆盖当前筛选下已加载的任务（见 [`crate::model::selection`]）。

use fluxdown_protocol::RpcErrorData;
use fluxdown_ui_components::{DialogIntent, dialog_footer, dialog_title, toast};
use gpui::{AppContext as _, ClickEvent, ClipboardItem, Context, Task, Window};
use gpui_component::WindowExt as _;

use crate::{
    commands::{ClearSelection, DeleteSelected, SelectAllTasks},
    dialogs::fetch::FilesMode,
    model::{errors, selection::CheckState},
    strings,
    view::{OfflineView, Refresh},
};

impl OfflineView {
    /// 选择收缩到当前筛选下仍可见的任务（列表或筛选变化后）。
    pub(crate) fn prune_selection(&mut self) {
        let order = self.list.visible_ids(self.filter);
        self.selection.retain_visible(&order);
    }

    /// 表头 / 全选控件的三态。
    pub(crate) fn selection_state(&self) -> CheckState {
        self.selection.state(&self.list.visible_ids(self.filter))
    }

    /// 勾选框切换一个任务。
    pub(crate) fn toggle_selected(&mut self, id: &str, cx: &mut Context<Self>) {
        self.selection.toggle(id);
        cx.notify();
    }

    /// 点行 / 卡片：Shift = 从锚点区间扩选，Cmd（macOS）/ Ctrl = 切换选中，否则打开详情。
    pub(crate) fn task_clicked(
        &mut self,
        id: String,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.modifiers();
        if modifiers.shift {
            let order = self.list.visible_ids(self.filter);
            self.selection.extend_to(&order, &id);
            cx.notify();
        } else if modifiers.secondary(cx) {
            self.toggle_selected(&id, cx);
        } else {
            self.open_files(id, FilesMode::Details, window, cx);
        }
    }

    /// 表头勾选框：已全选则清空，否则全选。
    pub(crate) fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.selection_state() == CheckState::All {
            self.selection.clear();
        } else {
            self.selection
                .select_all(&self.list.visible_ids(self.filter));
        }
        cx.notify();
    }

    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selection.is_empty() {
            self.selection.clear();
            cx.notify();
        }
    }

    // ───────────────────────── 键盘动作 ─────────────────────────

    pub(crate) fn on_select_all(
        &mut self,
        _: &SelectAllTasks,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection
            .select_all(&self.list.visible_ids(self.filter));
        cx.notify();
    }

    /// 没有选中项时让出按键（Esc 交给外层，例如关闭弹层）。
    pub(crate) fn on_clear_selection(
        &mut self,
        _: &ClearSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.is_empty() {
            cx.propagate();
        } else {
            self.clear_selection(cx);
        }
    }

    /// 没有选中项时让出按键。
    pub(crate) fn on_delete_selected(
        &mut self,
        _: &DeleteSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.is_empty() {
            cx.propagate();
        } else {
            self.confirm_delete_selected(window, cx);
        }
    }

    // ───────────────────────── 批量操作 ─────────────────────────

    /// 选中且不在删除中的任务 id（列表顺序）。
    fn deletable_selection(&self) -> Vec<String> {
        self.selection
            .ordered(&self.list.visible_ids(self.filter))
            .into_iter()
            .filter(|id| !self.deleting.contains(*id))
            .map(str::to_owned)
            .collect()
    }

    /// 确认后删除选中的任务；只选了一个时走单任务确认（带任务名）。
    pub(crate) fn confirm_delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_request() {
            return;
        }
        let ids = self.deletable_selection();
        match ids.as_slice() {
            [] => return,
            [id] => return self.confirm_delete(id, window, cx),
            _ => {}
        }
        let count = ids.len().to_string();
        let title = self.with(strings::DELETE_MANY_TITLE, &[("count", &count)], cx);
        let description = self.t(strings::DELETE_MANY_BODY, cx);
        let cancel = self.t(strings::CANCEL, cx);
        let confirm = self.t(strings::DELETE, cx);
        let view = cx.weak_entity();
        let epoch = self.account_epoch;
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            let ids = ids.clone();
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
                        if !this.can_request() || this.account_epoch != epoch {
                            return false;
                        }
                        // 确认框打开期间单个删除已发出的不再重复发。
                        let ids: Vec<String> = ids
                            .iter()
                            .filter(|id| !this.deleting.contains(*id))
                            .cloned()
                            .collect();
                        if ids.is_empty() {
                            return false;
                        }
                        this.delete_many(ids, cx);
                        true
                    })
                    .unwrap_or(false)
                })
        });
        self.track_dialog(window, cx);
    }

    /// 并发删除，全部返回后统一回写一次并汇总提示。
    fn delete_many(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let epoch = self.account_epoch;
        let requests: Vec<(String, Task<Result<(), RpcErrorData>>)> = ids
            .into_iter()
            .map(|id| {
                self.deleting.insert(id.clone());
                let request = cx.background_spawn(self.port.delete(id.clone()));
                (id, request)
            })
            .collect();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut results = Vec::with_capacity(requests.len());
            for (id, request) in requests {
                results.push((id, request.await));
            }
            let Ok(()) = this.update(cx, |this, cx| {
                if this.account_epoch == epoch {
                    this.finish_delete_many(results, cx);
                }
            }) else {
                // 页面已释放，停止回写。
                return;
            };
        })
        .detach();
    }

    fn finish_delete_many(
        &mut self,
        results: Vec<(String, Result<(), RpcErrorData>)>,
        cx: &mut Context<Self>,
    ) {
        let mut deleted = 0usize;
        let mut failures: Vec<RpcErrorData> = Vec::new();
        for (id, result) in results {
            self.deleting.remove(&id);
            match result {
                // 云端已不存在：同样从列表移除，按已删除计。
                Ok(()) => {
                    self.list.remove(&id);
                    deleted += 1;
                }
                Err(error) if errors::is_not_found(&error) => {
                    self.list.remove(&id);
                    deleted += 1;
                }
                Err(error) => failures.push(error),
            }
        }
        if deleted > 0 {
            self.list_changed(cx);
            self.refresh_quota(cx);
        }
        match failures.first() {
            None => {
                let message = if deleted == 1 {
                    self.t(strings::DELETED, cx)
                } else {
                    self.with(
                        strings::DELETED_MANY,
                        &[("count", &deleted.to_string())],
                        cx,
                    )
                };
                self.toast(toast::success(message), cx);
            }
            // 全部失败：按原因处理（未登录 / 未开通改页面状态，其余提示原因）。
            Some(error) if deleted == 0 => self.apply_failure(error, Refresh::Manual, cx),
            Some(error) => {
                let reason = self.t(errors::error_key(error), cx);
                let message = self.with(
                    strings::DELETE_PARTIAL,
                    &[
                        ("done", &deleted.to_string()),
                        ("failed", &failures.len().to_string()),
                        ("reason", &reason),
                    ],
                    cx,
                );
                self.toast(toast::warning(message), cx);
            }
        }
        cx.notify();
    }

    /// 复制选中任务的来源链接（每行一个，列表顺序）；没有链接的任务跳过。
    pub(crate) fn copy_selected_sources(&mut self, cx: &mut Context<Self>) {
        let order = self.list.visible_ids(self.filter);
        let urls: Vec<&str> = self
            .selection
            .ordered(&order)
            .into_iter()
            .filter_map(|id| self.list.find(id))
            .filter_map(|task| task.source.url.as_deref())
            .filter(|url| !url.is_empty())
            .collect();
        if urls.is_empty() {
            return;
        }
        let count = urls.len();
        cx.write_to_clipboard(ClipboardItem::new_string(urls.join("\n")));
        let message = if count == 1 {
            self.t(strings::COPIED, cx)
        } else {
            self.with(strings::COPIED_MANY, &[("count", &count.to_string())], cx)
        };
        self.toast(toast::success(message), cx);
    }

    /// 选中任务里有没有可复制的来源链接。
    pub(crate) fn selection_has_source(&self) -> bool {
        self.selection
            .ordered(&self.list.visible_ids(self.filter))
            .into_iter()
            .filter_map(|id| self.list.find(id))
            .any(|task| {
                task.source
                    .url
                    .as_deref()
                    .is_some_and(|url| !url.is_empty())
            })
    }
}
