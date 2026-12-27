//! 桌面端引导是否还没走完。
//!
//! 状态存为设备本地偏好 [`ONBOARDING_PREF_KEY`]（不在同步目录里）：桌面模式的 agent 启动时没有这个键
//! 就写入 [`ONBOARDING_PENDING`]，新安装和从没有引导的旧版升级上来的用户因此都会看到一次；桌面端在用户
//! 走完或跳过后改写为 [`ONBOARDING_DONE`]，之后升级不再显示。headless 实例没有这个键。

use std::collections::BTreeMap;

use serde_json::Value;

/// 引导的状态（设备本地偏好）。
pub const ONBOARDING_PREF_KEY: &str = "desktop.onboarding";
/// 引导还没走完；中途退出后下次仍会显示。
pub const ONBOARDING_PENDING: &str = "pending";
/// 用户已走完或跳过引导。
pub const ONBOARDING_DONE: &str = "done";

/// 偏好里的引导是否待显示。
///
/// ```
/// use std::collections::BTreeMap;
/// use fluxdown_protocol::onboarding::{
///     ONBOARDING_DONE, ONBOARDING_PENDING, ONBOARDING_PREF_KEY, onboarding_pending,
/// };
///
/// let mut preferences = BTreeMap::new();
/// assert!(!onboarding_pending(&preferences));
/// preferences.insert(ONBOARDING_PREF_KEY.to_owned(), ONBOARDING_PENDING.into());
/// assert!(onboarding_pending(&preferences));
/// preferences.insert(ONBOARDING_PREF_KEY.to_owned(), ONBOARDING_DONE.into());
/// assert!(!onboarding_pending(&preferences));
/// ```
#[must_use]
pub fn onboarding_pending(preferences: &BTreeMap<String, Value>) -> bool {
    preferences.get(ONBOARDING_PREF_KEY).and_then(Value::as_str) == Some(ONBOARDING_PENDING)
}
