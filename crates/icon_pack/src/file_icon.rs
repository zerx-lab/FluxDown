//! 文件图标：按偏好 `appearance.file_icon_pack` 选定的图标包绘制（下载页任务表 / 进度窗口 /
//! 拖拽预览、离线下载列表等共用）。
//!
//! 所选链含系统图标环节（`builtin:system`，桌面默认）时，经注入的 [`SystemIconSource`]
//! （`agent.platform.fileIcon`）取系统文件管理器（资源管理器 / Finder / GTK 图标主题）的图标：
//! - 走 GPUI 资产缓存（[`Window::use_asset`]）去重：同一「扩展名 + 物理像素」只取一次；图标
//!   内嵌在文件里的类型（`FILE_ICON_PER_FILE_EXTENSIONS`）由调用方在本机产物存在时按文件取，
//!   键里带完成时间，同名重新下载后换新图标。
//! - 请求中留空，避免先闪一下回退图标；取不到（未注入来源 / 失败）的结果同样缓存，本会话
//!   内不再重试，一直显示链上下一个图标包的图标。

use std::{pin::Pin, sync::Arc};

use fluxdown_protocol::PlatformFileIconParams;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, Asset, Global, Image, ImageFormat, IntoElement as _, ParentElement as _,
    Pixels, SharedString, Styled as _, Window, div, img, prelude::FluentBuilder as _,
};

use crate::{FileIconChoice, FileKind, active_icon_packs, pack_icon};

/// 已完成但文件已不在下载目录的行：图标与次要色文件名一起退淡。
const MISSING_FILE_OPACITY: f32 = 0.5;

/// 系统文件管理器图标的来源（app / 下载页注入，经 `agent.platform.fileIcon` 取 PNG）。
///
/// 返回 `None`（agent 不支持 / 失败 / 空图）时本会话内不再重试，回退到链上下一个图标包。
pub trait SystemIconSource: Send + Sync + 'static {
    fn system_icon(
        &self,
        params: PlatformFileIconParams,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send + 'static>>;
}

struct SystemIconSourceGlobal(Arc<dyn SystemIconSource>);

impl Global for SystemIconSourceGlobal {}

/// 注入系统图标来源；已注入时不覆盖。
pub fn install_system_icon_source(source: Arc<dyn SystemIconSource>, cx: &mut App) {
    if !cx.has_global::<SystemIconSourceGlobal>() {
        cx.set_global(SystemIconSourceGlobal(source));
    }
}

/// 系统图标的资产缓存键：相同的键只向来源取一次。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SystemIconKey {
    /// 小写、不带点；空 = 无扩展名。
    pub extension: SharedString,
    /// 按文件取时的本机路径；`None` = 按扩展名取。
    pub path: Option<SharedString>,
    /// 按文件取时的完成时间：同路径重新下载后换键。
    pub revision: i64,
    /// 物理像素边长。
    pub size: u32,
}

impl SystemIconKey {
    /// 按扩展名取（`path` 与 `revision` 留空）。
    pub fn for_extension(extension: SharedString, size: u32) -> Self {
        Self {
            extension,
            path: None,
            revision: 0,
            size,
        }
    }
}

enum SystemIconAsset {}

impl Asset for SystemIconAsset {
    type Source = SystemIconKey;
    type Output = Option<Arc<Image>>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let icon_source = cx
            .try_global::<SystemIconSourceGlobal>()
            .map(|global| Arc::clone(&global.0));
        async move {
            let params = PlatformFileIconParams {
                extension: source.extension.to_string(),
                path: source.path.map(|path| path.to_string()),
                size: source.size,
            };
            let png = icon_source?.system_icon(params).await?;
            Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
        }
    }
}

/// 小写扩展名：最后一个 `.` 之后的部分；为空或含 `/`（点在目录名里）时视为没有扩展名。
fn extension_of(lower_name: &str) -> SharedString {
    lower_name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| !extension.is_empty() && !extension.contains('/'))
        .map(|extension| SharedString::from(extension.to_owned()))
        .unwrap_or_default()
}

/// 只有文件名时的文件图标：与下载页任务表同一图标链（偏好 `appearance.file_icon_pack`），
/// 系统图标按扩展名取；未注入来源时系统环节回退到链上下一个图标包。
/// `lower_name` 已小写，`size` 为逻辑边长。
pub fn name_file_icon(
    lower_name: &str,
    kind: FileKind,
    size: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let extension = extension_of(lower_name);
    file_icon(
        lower_name,
        kind,
        |physical| SystemIconKey::for_extension(extension, physical),
        false,
        size,
        window,
        cx,
    )
}

/// 按图标链绘制文件图标的底层入口：调用方自定系统图标的键（例如按本机文件取），
/// `dimmed` 时图标退淡（文件已不在磁盘）。`system_key` 的参数为物理像素边长
/// （`size` 按窗口缩放换算，高分屏不糊）；链上没有系统环节时不会调用。
pub fn file_icon(
    lower_name: &str,
    kind: FileKind,
    system_key: impl FnOnce(u32) -> SystemIconKey,
    dimmed: bool,
    size: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(choice) = active_icon_packs(cx).resolve(lower_name, kind) else {
        return div().flex_none().size(size).into_any_element();
    };
    let fallback = match choice {
        FileIconChoice::Pack(icon) => icon,
        FileIconChoice::System { fallback } if kind == FileKind::Directory => fallback,
        FileIconChoice::System { fallback } => {
            let physical = (f32::from(size) * window.scale_factor()).ceil() as u32;
            let key = system_key(physical);
            match window.use_asset::<SystemIconAsset>(&key, cx) {
                None => return div().flex_none().size(size).into_any_element(),
                Some(Some(image)) => {
                    return img(image)
                        .flex_none()
                        .size(size)
                        .when(dimmed, |this| this.opacity(MISSING_FILE_OPACITY))
                        .into_any_element();
                }
                Some(None) => fallback,
            }
        }
    };
    let theme = active_theme(cx);
    let dark = theme.mode().is_dark();
    let color = theme.tokens().colors.muted_foreground;
    div()
        .flex_none()
        .when(dimmed, |this| this.opacity(MISSING_FILE_OPACITY))
        .child(pack_icon(&fallback, dark, size, color, window, cx))
        .into_any_element()
}

/// 只按文件名取图标包图标（拖拽预览等不取系统图标的场合）：系统环节直接用链上的下一个包。
pub fn pack_file_icon(
    lower_name: &str,
    kind: FileKind,
    size: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let icon = match active_icon_packs(cx).resolve(lower_name, kind) {
        Some(FileIconChoice::Pack(icon) | FileIconChoice::System { fallback: icon }) => icon,
        None => return div().flex_none().size(size).into_any_element(),
    };
    let theme = active_theme(cx);
    let dark = theme.mode().is_dark();
    let color = theme.tokens().colors.muted_foreground;
    pack_icon(&icon, dark, size, color, window, cx)
}
