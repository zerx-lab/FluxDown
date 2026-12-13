//! 「复制文件」：把选中的已完成任务产物以文件形式写入系统剪贴板（`agent.platform.copyTaskFiles`），
//! 之后可在文件管理器 / 聊天软件里直接粘贴。
//!
//! 由常驻 agent 写入而不是界面进程：GPUI 剪贴板只支持文本 / 图片，且 X11 上剪贴板内容归写入进程
//! 所有，界面关闭后 agent 仍在提供。入口为下载页右键 / 任务组右键 / 应用菜单，任务行条件见
//! [`crate::components::task_table::TaskMenuFacts::has_product_on_disk`]（可多选、要求全体成立），
//! 任务组只取已完成且产物仍在的成员（部分完成也可复制）；
//! 与 Web `model/actions.ts::copyTaskFiles` 一致。

use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData};
use fluxdown_ui_components::toast;
use fluxdown_ui_i18n::Translator;
use gpui::{Context, Window};
use gpui_component::WindowExt as _;

use crate::{
    actions::CopySelectedFiles, components::task_table::task_menu_facts_for,
    controller::DownloadsCommand, model::DownloadTaskView, pages::downloads::DownloadView,
    strings::error_text,
};

impl DownloadView {
    /// 右键 / 应用菜单「复制文件」。
    pub(crate) fn on_copy_selected_files(
        &mut self,
        _: &CopySelectedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.table_state.read(cx).delegate().selected_keys();
        let store = self.controller.store();
        // 应用菜单不随选区隐藏：选区里有任一任务产物不可用就整体不做（与右键交集语义一致）。
        let copyable = !selected.is_empty()
            && selected.iter().all(|key| {
                task_menu_facts_for(store, key).is_some_and(|facts| facts.has_product_on_disk())
            });
        if !copyable {
            return;
        }
        let task_ids = selected
            .iter()
            .map(|key| key.task_id().to_owned())
            .collect();
        self.copy_files(task_ids, window, cx);
    }

    /// 任务组右键「复制文件」：只复制组内已完成且产物仍在的成员（组内部分完成时仍可用，
    /// 与逐任务多选的「全体成立」不同——组是整体下载单元，复制可用的那部分更符合预期）。
    pub(crate) fn group_copy_files(
        &mut self,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = self.controller.store();
        let local = store.local();
        let task_ids = local
            .iter()
            .filter(|task| group_member_copyable(task, &group_id))
            .map(|task| task.key.task_id().to_owned())
            .collect::<Vec<_>>();
        drop(local);
        if task_ids.is_empty() {
            return;
        }
        self.copy_files(task_ids, window, cx);
    }

    /// 把 `task_ids` 的产物写入系统剪贴板，并统一处理成功 / 失败通知与缺失重扫。
    fn copy_files(&mut self, task_ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let copy = self
            .port
            .execute(DownloadsCommand::CopyTaskFiles { task_ids });
        let translator = self.translator.clone();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = copy.await;
            // 产物已被删除 / 移走：立即重扫，让行上的丢失标记跟上磁盘现状（同「打开文件」失败）。
            if matches!(&result, Err(error) if error.code == ApplicationErrorCode::NotFound)
                && this
                    .update(cx, |this, cx| this.rescan_files_now(cx))
                    .is_err()
            {
                // 视图已释放：窗口随之关闭，没有可通知的对象。
                return;
            }
            let notification = translator.read_with(cx, |translator, _| match &result {
                Ok(_) => toast::success(translator.text("fileCopiedToClipboard").to_owned()),
                Err(error) => toast::error(failure_text(translator, error)),
            });
            if let Err(error) = handle.update(cx, |_, window, cx| {
                window.push_notification(notification, cx);
            }) {
                eprintln!("window closed before the copy-files result: {error:#}");
            }
        })
        .detach();
    }
}

/// 组成员可被「复制文件」：属于该组、已完成且产物仍在下载目录。
pub(crate) fn group_member_copyable(task: &DownloadTaskView, group_id: &str) -> bool {
    task.group_id == group_id && task.has_local_file()
}

fn failure_text(translator: &Translator, error: &RpcErrorData) -> String {
    match error.code {
        ApplicationErrorCode::NotFound => translator.text("copyFileErrNotFound").to_owned(),
        ApplicationErrorCode::Unsupported => translator.text("copyFileErrUnsupported").to_owned(),
        _ => format!(
            "{} {}",
            translator.text("copyFileFailed"),
            error_text(translator, error)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::group_member_copyable;
    use crate::model::DownloadTaskView;
    use fluxdown_protocol::TaskDto;

    fn view(task_id: &str, group_id: &str, status: i32, file_missing: bool) -> DownloadTaskView {
        let dto: TaskDto = serde_json::from_value(serde_json::json!({
            "taskId": task_id, "url": "https://example.com/f", "fileName": "f.zip",
            "saveDir": "/tmp", "status": status, "downloadedBytes": 0, "totalBytes": 10,
            "errorMessage": "", "createdAt": "1", "proxyUrl": "", "queueId": "",
            "checksum": "", "groupId": group_id, "fileMissing": file_missing
        }))
        .expect("task");
        DownloadTaskView::local(&dto, None, false)
    }

    #[test]
    fn group_copy_takes_only_completed_members_with_product_on_disk() {
        // 部分完成的组：只复制已完成且产物仍在的成员；丢失 / 失败 / 别组成员都不参与。
        let views = [
            view("done", "g1", 3, false),
            view("missing", "g1", 3, true),
            view("failed", "g1", 4, false),
            view("other", "g2", 3, false),
        ];
        let selected: Vec<&str> = views
            .iter()
            .filter(|task| group_member_copyable(task, "g1"))
            .map(|task| task.key.task_id())
            .collect();
        assert_eq!(selected, ["done"]);
        assert!(views.iter().all(|task| !group_member_copyable(task, "g3")));
    }
}
