//! 首次安装引导：开场 → 主题 / 主题色 / 浏览器扩展 / 磁力与种子 / 保存位置 / 匿名数据 → 主界面。
//!
//! 新安装或从没有引导的旧版升级后显示一次（agent 判定，见 `fluxdown_protocol::onboarding`）。本 crate 只负责界面
//! 与选择；写设置、装扩展、改默认程序都经 [`OnboardingHost`] 交给 app。

mod host;
mod layout;
mod model;
mod motion;
mod palette;
mod stage;
mod strings;
mod view;
mod widgets;

pub use host::{BrowserTarget, OnboardingEvent, OnboardingHost, PrivacySetting};
pub use view::OnboardingView;
