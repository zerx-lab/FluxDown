//! 引导需要宿主完成的事，由 app 实现。

use std::path::{Path, PathBuf};

use fluxdown_protocol::browser_extension::BrowserKind;
use fluxdown_ui_theme::{AccentScheme, BuiltinThemeId};
use gpui::{App, Bounds, Pixels};

/// 本机检测到的、能安装 FluxDown 扩展的浏览器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserTarget {
    pub kind: BrowserKind,
    /// 扩展已经装好，不必再装。
    pub installed: bool,
}

/// 引导默认开启、可当场关掉的两项匿名数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivacySetting {
    /// 匿名使用统计。
    Analytics,
    /// CDN 加速网络。
    CdnNetwork,
}

/// 引导与应用其余部分的唯一接口。
///
/// 写入都是即发即忘：失败由宿主的设置存储回滚并提示，引导不等待结果。外观偏好写入后，引导从主题
/// 全局状态读回实际配色，因此「选什么就看到什么」。
pub trait OnboardingHost {
    fn select_theme(&self, theme: BuiltinThemeId, cx: &mut App);

    /// `argb` 只在 `scheme` 为自定义时有意义。
    fn select_accent(&self, scheme: AccentScheme, argb: u32, cx: &mut App);

    /// 空列表（没有受支持的浏览器，或尚未探测到）时不显示「接管浏览器下载」。
    fn browsers(&self, cx: &App) -> Vec<BrowserTarget>;

    /// 在该浏览器里打开扩展安装页。
    fn install_extension(&self, browser: BrowserKind, cx: &mut App);

    /// 系统不支持更改默认程序（或尚未探测到）时不显示「接管磁力和种子」。
    fn links_supported(&self, cx: &App) -> bool;

    /// 磁力链接与种子文件是否已经默认用 FluxDown 打开。
    fn opens_links(&self, cx: &App) -> bool;

    /// 设为 / 取消磁力链接与种子文件的默认程序；系统可能弹出确认框。
    fn set_opens_links(&self, enabled: bool, cx: &mut App);

    /// 系统「下载」文件夹；取不到时不提供该选项。
    fn downloads_dir(&self) -> Option<PathBuf>;

    /// 系统「桌面」文件夹；取不到时不提供该选项。
    fn desktop_dir(&self) -> Option<PathBuf>;

    /// 用户已设置的保存位置；没设置过为 `None`。
    fn save_dir(&self, cx: &App) -> Option<PathBuf>;

    fn set_save_dir(&self, dir: &Path, cx: &mut App);

    fn privacy(&self, setting: PrivacySetting, cx: &App) -> bool;

    fn set_privacy(&self, setting: PrivacySetting, enabled: bool, cx: &mut App);

    /// 主界面各区域的外框（窗口坐标），收尾时粒子沿它们描边。
    fn shell_regions(&self, cx: &App) -> Vec<Bounds<Pixels>>;
}

/// 引导的进展；宿主据此准备并露出主界面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnboardingEvent {
    /// 用户完成或跳过引导：不应再显示它。主界面此刻应在引导之下布局好。
    Completed,
    /// 引导开始淡出，露出主界面。
    Revealing,
    /// 收尾动画播完，可以移除引导视图。
    Finished,
}
