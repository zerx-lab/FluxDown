//! 任务文件图标：委托 `fluxdown_ui_icon_pack` 按偏好 `appearance.file_icon_pack` 选定的图标包
//! 绘制（任务表选择列、进度窗口、拖拽预览共用）。
//!
//! 本模块只负责下载页特有的部分：系统图标经下载端口（`agent.platform.fileIcon`）取，图标内嵌在
//! 文件里的类型（`FILE_ICON_PER_FILE_EXTENSIONS`）在本机产物存在时按文件取、键里带完成时间。

use std::{pin::Pin, sync::Arc};

use fluxdown_protocol::{FILE_ICON_PER_FILE_EXTENSIONS, PlatformFileIconParams};
use fluxdown_ui_icon_pack::{
    FileKind, SystemIconKey, SystemIconSource, file_icon, install_system_icon_source,
    pack_file_icon,
};
use gpui::{AnyElement, App, Pixels, SharedString, Window};

use crate::{
    controller::{DownloadsCommand, DownloadsPort, DownloadsResult},
    model::DownloadTaskView,
};

/// 经下载端口取系统图标（所有下载窗口共用同一个 agent 连接）。
struct PortIconSource(Arc<dyn DownloadsPort>);

impl SystemIconSource for PortIconSource {
    fn system_icon(
        &self,
        params: PlatformFileIconParams,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send + 'static>> {
        let future = self.0.execute(DownloadsCommand::FileIcon(params));
        Box::pin(async move {
            match future.await {
                Ok(DownloadsResult::FileIcon(png)) if !png.is_empty() => Some(png),
                _ => None,
            }
        })
    }
}

/// 注入取图标用的端口；已注入时不覆盖。
pub(crate) fn install_port(port: &Arc<dyn DownloadsPort>, cx: &mut App) {
    install_system_icon_source(Arc::new(PortIconSource(Arc::clone(port))), cx);
}

fn task_system_key(task: &DownloadTaskView, size: u32) -> SystemIconKey {
    let extension = task.file_extension.clone();
    let path = (task.has_local_file()
        && FILE_ICON_PER_FILE_EXTENSIONS.contains(&extension.as_ref()))
    .then(|| task.local_file_path())
    .flatten()
    .map(|path| SharedString::from(path.to_string_lossy().into_owned()));
    let revision = if path.is_some() {
        task.completed_at_secs
    } else {
        0
    };
    SystemIconKey {
        extension,
        path,
        revision,
        size,
    }
}

/// 任务的文件图标，`size` 为逻辑边长（系统图标与彩色图标按窗口缩放换算物理像素，高分屏不糊）。
pub(crate) fn task_file_icon(
    task: &DownloadTaskView,
    size: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    file_icon(
        &task.name_fold,
        task.kind,
        |physical| task_system_key(task, physical),
        task.is_file_missing(),
        size,
        window,
        cx,
    )
}

/// 只有文件名、没有任务行时的图标（「文件已存在」窗口：目标文件尚无本机任务产物）：
/// 与任务表同一图标链，系统图标按扩展名取。
pub(crate) fn name_file_icon(
    lower_name: &str,
    kind: FileKind,
    extension: &SharedString,
    size: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    file_icon(
        lower_name,
        kind,
        |physical| SystemIconKey::for_extension(extension.clone(), physical),
        false,
        size,
        window,
        cx,
    )
}

/// 只按文件名取图标包图标（拖拽预览等不取系统图标的场合）：系统环节直接用链上的下一个包。
pub(crate) fn named_file_icon(
    lower_name: &str,
    kind: FileKind,
    size: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    pack_file_icon(lower_name, kind, size, window, cx)
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use fluxdown_ui_icon_pack::{IconPackState, SystemIconKey};
    use gpui::SharedString;

    use super::{FileKind, Window, file_icon};

    /// 图标只能在渲染阶段绘制（彩色图标包经 `Window::use_asset` 取栅格）。
    struct IconTest {
        kind: FileKind,
        system_lookups: Rc<Cell<usize>>,
    }

    impl gpui::Render for IconTest {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let lookups = Rc::clone(&self.system_lookups);
            file_icon(
                "shows.mkv",
                self.kind,
                move |physical| {
                    lookups.set(lookups.get() + 1);
                    SystemIconKey::for_extension(SharedString::from("mkv"), physical)
                },
                false,
                gpui::px(16.0),
                window,
                cx,
            )
        }
    }

    /// 用 `pack` 渲染一次 `shows.mkv`，返回请求系统图标的次数。
    fn system_lookups(pack: &str, kind: FileKind) -> usize {
        let lookups = Rc::new(Cell::new(0));
        let mut app = gpui::TestApp::new();
        app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
            cx.set_global(IconPackState::new(pack));
        });
        let system_lookups = Rc::clone(&lookups);
        let mut win = app.open_window(move |_, _| IconTest {
            kind,
            system_lookups,
        });
        win.draw();
        lookups.get()
    }

    #[test]
    fn directory_skips_system_file_icon_lookup() {
        // 对照：同名普通文件会请求，说明确实走到了系统图标环节。
        assert!(system_lookups("builtin:system", FileKind::Video) > 0);
        assert_eq!(system_lookups("builtin:system", FileKind::Directory), 0);
    }

    /// 默认包是彩色图标：在这里绘制不得 panic，也不经过系统图标。
    #[test]
    fn default_pack_draws_directory_icon() {
        assert_eq!(
            system_lookups(fluxdown_ui_icon_pack::DEFAULT_PACK, FileKind::Directory),
            0
        );
    }
}
