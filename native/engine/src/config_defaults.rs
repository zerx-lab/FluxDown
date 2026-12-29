//! 订阅地址等配置项的内置默认值。

/// 默认社区订阅源（`server.met`）。
///
/// - `upd.emule-security.org` —— eMule Security Team 官方列表，社区最常用。
/// - `shortypower.org` —— 长期维护的备用列表，https。
#[cfg(feature = "ed2k")]
pub(crate) const DEFAULT_SERVER_MET_URLS: &[&str] = &[
    "https://upd.emule-security.org/server.met",
    "https://www.shortypower.org/server.met",
];

/// 返回内置订阅 URL 列表（换行分隔），用于首次启动填充默认配置。
#[cfg(feature = "ed2k")]
#[must_use]
pub fn default_server_met_urls() -> String {
    DEFAULT_SERVER_MET_URLS.join("\n")
}

/// Default community subscription sources.
///
/// Both serve curated "best" lists (~20-60 trackers, auto-updated, heavy
/// overlap — hence the dedup in [`merge_dedup`]):
/// - `trackerslist.com` — XIU2/TrackersListCollection official CDN, the most
///   popular list in the CN community and reachable from mainland China.
/// - `ngosang.github.io` — ngosang/trackerslist (52.9k stars, updated daily,
///   ranked by latency) via GitHub Pages, which is more reachable than
///   `raw.githubusercontent.com`.
#[cfg(feature = "bt")]
pub(crate) const DEFAULT_SUBSCRIPTION_URLS: &[&str] = &[
    "https://trackerslist.com/best.txt",
    "https://ngosang.github.io/trackerslist/trackers_best.txt",
];

/// Return the built-in subscription URL list as a newline-separated string.
/// Used to populate the default config value on first launch.
#[cfg(feature = "bt")]
pub fn default_subscription_urls() -> String {
    DEFAULT_SUBSCRIPTION_URLS.join("\n")
}
