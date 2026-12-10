//! RSS 订阅列表的筛选、排序与本地视图偏好（`desktop.rss.view`）。

use std::cmp::Ordering;

use fluxdown_protocol::RssSourceDto;
use serde_json::{Value, json};

/// Agent 本地偏好键（设备本地，不云同步）。
pub(crate) const RSS_VIEW_PREFS_KEY: &str = "desktop.rss.view";

/// 订阅列表排序字段。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourceSortKey {
    /// 按用户拖拽维护的 `position` 顺序。
    #[default]
    Manual,
    /// 按显示名（`name`，空回退 `url`）排序。
    Name,
    /// 按配置修改时间（`updated_at`）排序。
    UpdatedAt,
    /// 按最近抓取时间（`last_fetch_at`）排序。
    LastFetchAt,
    /// 按未读条目数（`unread_count`）排序。
    UnreadCount,
}

impl SourceSortKey {
    pub(crate) const ALL: [Self; 5] = [
        Self::Manual,
        Self::Name,
        Self::UpdatedAt,
        Self::LastFetchAt,
        Self::UnreadCount,
    ];

    #[must_use]
    pub(crate) const fn label_key(self) -> &'static str {
        match self {
            Self::Manual => "rssSourceSortManual",
            Self::Name => "rssSourceSortName",
            Self::UpdatedAt => "rssSourceSortUpdated",
            Self::LastFetchAt => "rssSourceSortLastFetch",
            Self::UnreadCount => "rssSourceSortUnread",
        }
    }

    #[must_use]
    pub(crate) const fn default_dir(self) -> SourceSortDir {
        match self {
            Self::Manual | Self::Name => SourceSortDir::Asc,
            Self::UpdatedAt | Self::LastFetchAt | Self::UnreadCount => SourceSortDir::Desc,
        }
    }

    #[must_use]
    pub(crate) const fn supports_direction(self) -> bool {
        !matches!(self, Self::Manual)
    }

    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Name => "name",
            Self::UpdatedAt => "updatedAt",
            Self::LastFetchAt => "lastFetchAt",
            Self::UnreadCount => "unreadCount",
        }
    }

    #[must_use]
    pub(crate) fn parse(raw: &str) -> Self {
        match raw {
            "name" => Self::Name,
            "updatedAt" => Self::UpdatedAt,
            "lastFetchAt" => Self::LastFetchAt,
            "unreadCount" => Self::UnreadCount,
            _ => Self::Manual,
        }
    }
}

/// 排序方向。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourceSortDir {
    #[default]
    Asc,
    Desc,
}

impl SourceSortDir {
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }

    #[must_use]
    pub(crate) fn parse(raw: &str, fallback: Self) -> Self {
        match raw {
            "asc" => Self::Asc,
            "desc" => Self::Desc,
            _ => fallback,
        }
    }
}

/// 订阅列表快速状态筛选（不持久化，避免下次打开误以为订阅丢失）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourceStatusFilter {
    #[default]
    All,
    Unread,
    Failing,
    Disabled,
}

impl SourceStatusFilter {
    pub(crate) const ALL: [Self; 4] = [Self::All, Self::Unread, Self::Failing, Self::Disabled];

    #[must_use]
    pub(crate) const fn label_key(self) -> &'static str {
        match self {
            Self::All => "rssSourceFilterAll",
            Self::Unread => "rssSourceFilterUnread",
            Self::Failing => "rssSourceFilterFailing",
            Self::Disabled => "rssSourceFilterDisabled",
        }
    }

    #[must_use]
    pub(crate) fn matches(self, source: &RssSourceDto) -> bool {
        match self {
            Self::All => true,
            Self::Unread => source.unread_count > 0,
            Self::Failing => !source.last_error.is_empty(),
            Self::Disabled => !source.enabled,
        }
    }
}

/// 持久化到 `desktop.rss.view` 的视图偏好。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct RssViewPrefs {
    pub(crate) source_sort: SourceSortKey,
    pub(crate) source_sort_dir: SourceSortDir,
    pub(crate) items_oldest_first: bool,
}

impl RssViewPrefs {
    #[must_use]
    pub(crate) fn from_value(value: &Value) -> Self {
        let Some(map) = value.as_object() else {
            return Self::default();
        };
        let source_sort = map
            .get("sourceSort")
            .and_then(Value::as_str)
            .map_or(SourceSortKey::Manual, SourceSortKey::parse);
        let source_sort_dir = map
            .get("sourceSortDir")
            .and_then(Value::as_str)
            .map_or_else(
                || source_sort.default_dir(),
                |raw| SourceSortDir::parse(raw, source_sort.default_dir()),
            );
        let items_oldest_first = map
            .get("itemsOldestFirst")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Self {
            source_sort,
            source_sort_dir,
            items_oldest_first,
        }
    }

    #[must_use]
    pub(crate) fn to_value(self) -> Value {
        json!({
            "sourceSort": self.source_sort.as_str(),
            "sourceSortDir": self.source_sort_dir.as_str(),
            "itemsOldestFirst": self.items_oldest_first,
        })
    }
}

/// 订阅源展示名：优先 `name`，空则回退 `url`。
#[must_use]
pub(crate) fn source_display_name(source: &RssSourceDto) -> &str {
    if source.name.trim().is_empty() {
        source.url.as_str()
    } else {
        source.name.as_str()
    }
}

/// 是否允许拖拽重排：仅在自定义顺序且未激活搜索/状态筛选、且订阅数大于 1 时允许。
#[must_use]
pub(crate) fn can_reorder_sources(
    total_sources: usize,
    query: &str,
    filter: SourceStatusFilter,
    sort: SourceSortKey,
) -> bool {
    total_sources > 1
        && query.trim().is_empty()
        && filter == SourceStatusFilter::All
        && sort == SourceSortKey::Manual
}

/// 按状态筛选、关键词（匹配 `name` 与 `url`）和排序规则计算可见订阅索引。
#[must_use]
pub(crate) fn visible_source_indices(
    sources: &[RssSourceDto],
    query: &str,
    filter: SourceStatusFilter,
    sort: SourceSortKey,
    dir: SourceSortDir,
) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    let mut indices: Vec<usize> = sources
        .iter()
        .enumerate()
        .filter(|(_, source)| {
            if !filter.matches(source) {
                return false;
            }
            if needle.is_empty() {
                return true;
            }
            source.name.to_lowercase().contains(&needle)
                || source.url.to_lowercase().contains(&needle)
        })
        .map(|(index, _)| index)
        .collect();

    if sort == SourceSortKey::Manual {
        return indices;
    }

    indices.sort_by(|&ai, &bi| {
        let a = &sources[ai];
        let b = &sources[bi];
        let ord = match sort {
            SourceSortKey::Manual => Ordering::Equal,
            SourceSortKey::Name => {
                let left = source_display_name(a).to_lowercase();
                let right = source_display_name(b).to_lowercase();
                apply_dir(left.cmp(&right), dir)
            }
            SourceSortKey::UpdatedAt => compare_timestamp(a.updated_at, b.updated_at, dir),
            SourceSortKey::LastFetchAt => compare_timestamp(a.last_fetch_at, b.last_fetch_at, dir),
            SourceSortKey::UnreadCount => apply_dir(a.unread_count.cmp(&b.unread_count), dir),
        };
        ord.then_with(|| ai.cmp(&bi))
    });
    indices
}

fn apply_dir(ord: Ordering, dir: SourceSortDir) -> Ordering {
    match dir {
        SourceSortDir::Asc => ord,
        SourceSortDir::Desc => ord.reverse(),
    }
}

/// 时间戳比较：`<= 0`（从未/未记录）始终沉底，不随升/降序浮到顶部。
fn compare_timestamp(a: i64, b: i64, dir: SourceSortDir) -> Ordering {
    let missing = (a <= 0).cmp(&(b <= 0));
    if missing != Ordering::Equal {
        return missing;
    }
    apply_dir(a.cmp(&b), dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(value: Value) -> RssSourceDto {
        serde_json::from_value(value).expect("sample dto")
    }

    #[test]
    fn filter_by_query_matches_name_and_url_case_insensitively() {
        let sources = vec![
            sample(json!({
                "sourceId": "1",
                "name": "Anime Weekly",
                "url": "https://sub.example.com/a",
            })),
            sample(json!({
                "sourceId": "2",
                "name": "",
                "url": "https://RUST-lang.org/feed.xml",
                "unreadCount": 2,
            })),
            sample(json!({
                "sourceId": "3",
                "name": "Podcast",
                "url": "https://audio.test/rss",
                "enabled": false,
                "lastError": "timeout",
            })),
        ];
        assert_eq!(
            visible_source_indices(
                &sources,
                "  rust-lang ",
                SourceStatusFilter::All,
                SourceSortKey::Manual,
                SourceSortDir::Asc,
            ),
            vec![1]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "anime",
                SourceStatusFilter::All,
                SourceSortKey::Manual,
                SourceSortDir::Asc,
            ),
            vec![0]
        );
    }

    #[test]
    fn status_filters_partition_unread_failing_and_disabled() {
        let sources = vec![
            sample(json!({ "sourceId": "1", "name": "A", "url": "https://a", "unreadCount": 3 })),
            sample(json!({ "sourceId": "2", "name": "B", "url": "https://b", "lastError": "502" })),
            sample(
                json!({ "sourceId": "3", "name": "C", "url": "https://c", "enabled": false, "unreadCount": 1 }),
            ),
        ];
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::Unread,
                SourceSortKey::Manual,
                SourceSortDir::Asc,
            ),
            vec![0, 2]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::Failing,
                SourceSortKey::Manual,
                SourceSortDir::Asc,
            ),
            vec![1]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::Disabled,
                SourceSortKey::Manual,
                SourceSortDir::Asc,
            ),
            vec![2]
        );
    }

    #[test]
    fn sort_by_name_updated_last_fetch_and_unread_keeps_missing_timestamps_last() {
        let sources = vec![
            sample(
                json!({ "sourceId": "1", "name": "charlie", "url": "https://c", "unreadCount": 1, "updatedAt": 0, "lastFetchAt": 100 }),
            ),
            sample(
                json!({ "sourceId": "2", "name": "Alpha", "url": "https://a", "unreadCount": 5, "updatedAt": 200, "lastFetchAt": 0 }),
            ),
            sample(
                json!({ "sourceId": "3", "name": "", "url": "https://beta.test", "unreadCount": 0, "updatedAt": 300, "lastFetchAt": 500 }),
            ),
        ];
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::All,
                SourceSortKey::Name,
                SourceSortDir::Asc,
            ),
            vec![1, 0, 2]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::All,
                SourceSortKey::UpdatedAt,
                SourceSortDir::Desc,
            ),
            vec![2, 1, 0]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::All,
                SourceSortKey::UpdatedAt,
                SourceSortDir::Asc,
            ),
            vec![1, 2, 0]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::All,
                SourceSortKey::LastFetchAt,
                SourceSortDir::Desc,
            ),
            vec![2, 0, 1]
        );
        assert_eq!(
            visible_source_indices(
                &sources,
                "",
                SourceStatusFilter::All,
                SourceSortKey::UnreadCount,
                SourceSortDir::Desc,
            ),
            vec![1, 0, 2]
        );
    }

    #[test]
    fn reorder_disabled_when_filtered_or_non_manual() {
        assert!(can_reorder_sources(
            2,
            "",
            SourceStatusFilter::All,
            SourceSortKey::Manual
        ));
        assert!(!can_reorder_sources(
            1,
            "",
            SourceStatusFilter::All,
            SourceSortKey::Manual
        ));
        assert!(!can_reorder_sources(
            3,
            "q",
            SourceStatusFilter::All,
            SourceSortKey::Manual
        ));
        assert!(!can_reorder_sources(
            3,
            "",
            SourceStatusFilter::Failing,
            SourceSortKey::Manual
        ));
        assert!(!can_reorder_sources(
            3,
            "",
            SourceStatusFilter::All,
            SourceSortKey::UpdatedAt
        ));
    }

    #[test]
    fn prefs_roundtrip_and_fallback() {
        let prefs = RssViewPrefs {
            source_sort: SourceSortKey::UpdatedAt,
            source_sort_dir: SourceSortDir::Asc,
            items_oldest_first: true,
        };
        assert_eq!(RssViewPrefs::from_value(&prefs.to_value()), prefs);
        assert_eq!(
            RssViewPrefs::from_value(&json!(null)),
            RssViewPrefs::default()
        );
        assert_eq!(
            RssViewPrefs::from_value(&json!({ "sourceSort": "lastFetchAt" })),
            RssViewPrefs {
                source_sort: SourceSortKey::LastFetchAt,
                source_sort_dir: SourceSortDir::Desc,
                items_oldest_first: false,
            }
        );
    }
}
