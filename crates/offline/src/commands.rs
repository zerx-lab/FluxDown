//! 离线下载页的键盘动作。键位由 app 装配（跟随下载列表同名快捷键的键位）；本 crate 只定义动作
//! 并在 [`crate::OfflineView`] 根元素上注册处理器。

use gpui::actions;

actions!(
    offline,
    [
        /// 选中当前筛选下的全部已加载任务。
        SelectAllTasks,
        /// 清空任务选择。
        ClearSelection,
        /// 删除选中的任务（先确认）。
        DeleteSelected,
    ]
);

/// 离线下载页根元素的键位上下文名。
pub const KEY_CONTEXT: &str = "OfflineView";
