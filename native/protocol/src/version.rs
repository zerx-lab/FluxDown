//! 插件 `minAppVersion` 门槛与市场选版（agent 与客户端共用）。
//!
//! 引擎不依赖 wire 层：`fluxdown_engine::plugin::semver` 与 `plugin::market` 另有同规则实现，
//! 由 `fluxdown_engine_protocol` 的对照测试锁住，改一侧须同步另一侧。

use std::collections::HashSet;

use crate::daemon::MarketEntryDto;

/// 在架（未撤回）条目的 `yanked` 值。
const LISTED: &str = "none";

/// 解析 `MAJOR.MINOR.PATCH`（可带前导 `v`），忽略 `-rc.N` / `+build` 后缀。
///
/// ```
/// use fluxdown_protocol::version::parse_semver;
/// assert_eq!(parse_semver("v1.2.3-rc.1"), Some((1, 2, 3)));
/// assert_eq!(parse_semver("1.2"), None);
/// ```
#[must_use]
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// `have >= min`（三段比较）；任一侧无法解析返回 `false`。
///
/// ```
/// use fluxdown_protocol::version::satisfies_min;
/// assert!(satisfies_min("0.6.15-rc.1", "0.6.15"));
/// assert!(!satisfies_min("0.6.14", "0.6.15"));
/// ```
#[must_use]
pub fn satisfies_min(have: &str, min: &str) -> bool {
    match (parse_semver(have), parse_semver(min)) {
        (Some(have), Some(min)) => have >= min,
        _ => false,
    }
}

/// 未注入发布版本的本地构建所报的产品版本（[`crate::APP_VERSION`] 回退到本 crate 版本）。
/// 它不代表任何发布版本，`minAppVersion` 门槛按「版本未知」从宽放行，否则插件作者用开发版
/// 既装不了也看不到声明了门槛的插件。引擎与 Web 各有同值镜像（engine-local
/// `semver::UNRELEASED_APP_VERSION`、Web `logic.ts`），由对照测试锁住。
pub const UNRELEASED_APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 版本为 `app_version` 的宿主能否运行要求 `min_app_version` 的插件版本：插件未声明或宿主
/// 版本未知（空串或 [`UNRELEASED_APP_VERSION`]）时放行，与引擎加载门槛一致。
#[must_use]
pub fn supports_min_app_version(app_version: &str, min_app_version: &str) -> bool {
    min_app_version.is_empty()
        || app_version.is_empty()
        || app_version == UNRELEASED_APP_VERSION
        || satisfies_min(app_version, min_app_version)
}

/// 某插件应展示 / 安装的在架条目：本版本能装的里 `sequence` 最大者；一个都装不上时取最新的
/// 在架条目，调用方据 [`supports_min_app_version`] 提示升级而不是安装。
#[must_use]
pub fn preferred_market_entry<'a>(
    entries: &'a [MarketEntryDto],
    plugin_id: &str,
    app_version: &str,
) -> Option<&'a MarketEntryDto> {
    entries
        .iter()
        .filter(|entry| entry.plugin_id == plugin_id && entry.yanked == LISTED)
        .max_by_key(|entry| {
            (
                supports_min_app_version(app_version, &entry.min_app_version),
                entry.sequence,
            )
        })
}

/// 剔除本版本装不上、而同插件另有可装在架版本的条目，让只按 `sequence` 选版的客户端拿到
/// 可装版本。撤回条目一律保留（已装版本的撤回标记要用）。
pub fn retain_installable_market_entries(entries: &mut Vec<MarketEntryDto>, app_version: &str) {
    let supported =
        |entry: &MarketEntryDto| supports_min_app_version(app_version, &entry.min_app_version);
    let keep: Vec<bool> = {
        let installable: HashSet<&str> = entries
            .iter()
            .filter(|entry| entry.yanked == LISTED && supported(entry))
            .map(|entry| entry.plugin_id.as_str())
            .collect();
        entries
            .iter()
            .map(|entry| {
                entry.yanked != LISTED
                    || supported(entry)
                    || !installable.contains(entry.plugin_id.as_str())
            })
            .collect()
    };
    let mut keep = keep.into_iter();
    entries.retain(|_| keep.next().unwrap_or(true));
}

#[cfg(test)]
mod tests {
    use super::{
        UNRELEASED_APP_VERSION, preferred_market_entry, retain_installable_market_entries,
        satisfies_min, supports_min_app_version,
    };
    use crate::daemon::MarketEntryDto;

    fn entry(id: &str, version: &str, sequence: u64, min: &str, yanked: &str) -> MarketEntryDto {
        serde_json::from_value(serde_json::json!({
            "pluginId": id, "version": version, "sequence": sequence, "contentHash": "",
            "minAppVersion": min, "yanked": yanked,
        }))
        .unwrap()
    }

    fn versions(entries: &[MarketEntryDto]) -> Vec<&str> {
        entries.iter().map(|e| e.version.as_str()).collect()
    }

    #[test]
    fn a_preview_build_counts_as_its_release_version() {
        assert!(satisfies_min("0.6.15-rc.1", "0.6.15"));
        assert!(satisfies_min("v0.6.15", "0.6.15-rc.3"));
        assert!(!satisfies_min("0.6.14-rc.9", "0.6.15"));
    }

    #[test]
    fn an_incompatible_latest_version_falls_back_to_the_newest_installable_one() {
        let mut entries = vec![
            entry("a@b", "1.0.0", 1, "0.5.0", "none"),
            entry("a@b", "1.1.0", 2, "", "none"),
            entry("a@b", "2.0.0", 4, "0.7.0", "none"),
            entry("a@b", "1.2.0", 3, "0.6.0", "malicious"),
            entry("c@d", "3.0.0", 5, "0.7.0", "none"),
        ];
        let preferred = preferred_market_entry(&entries, "a@b", "0.6.0").unwrap();
        assert_eq!(preferred.version, "1.1.0");
        // 一个都装不上时仍返回最新在架条目，供提示升级。
        let preferred = preferred_market_entry(&entries, "c@d", "0.6.0").unwrap();
        assert_eq!(preferred.version, "3.0.0");

        retain_installable_market_entries(&mut entries, "0.6.0");
        assert_eq!(versions(&entries), ["1.0.0", "1.1.0", "1.2.0", "3.0.0"]);
    }

    #[test]
    fn an_unknown_host_version_keeps_every_entry() {
        for host in ["", UNRELEASED_APP_VERSION] {
            let mut entries = vec![
                entry("a@b", "1.0.0", 1, "", "none"),
                entry("a@b", "2.0.0", 2, "99.0.0", "none"),
            ];
            retain_installable_market_entries(&mut entries, host);
            assert_eq!(versions(&entries), ["1.0.0", "2.0.0"], "{host:?}");
            assert_eq!(
                preferred_market_entry(&entries, "a@b", host)
                    .unwrap()
                    .version,
                "2.0.0",
                "{host:?}"
            );
        }
        // 只认本地构建的回退值本身：低版本的发布版照常受门槛约束。
        assert!(!supports_min_app_version("0.1.44", "0.6.0"));
    }
}
