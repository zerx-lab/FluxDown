//! 本 crate 用到的 i18n 键。文案在共享目录 `assets/i18n/{en,zh}.json`，代码里只引用键名；
//! 测试保证每个键在英文基线与简体中文里都存在且非空。

macro_rules! keys {
    ($($name:ident = $key:literal,)*) => {
        $(pub(crate) const $name: &str = $key;)*

        /// 全部键（测试用）。
        #[cfg(test)]
        pub(crate) const ALL: &[&str] = &[$($key,)*];
    };
}

keys! {
    // 页头
    TITLE = "offlineTitle",
    SUBTITLE = "offlineSubtitle",
    REFRESH = "offlineRefresh",
    NEW_TASK = "offlineNewTask",
    // 额度指示
    QUOTA_TITLE = "offlineQuotaTitle",
    QUOTA_COMPACT = "offlineQuotaCompact",
    QUOTA_RETENTION = "offlineQuotaRetention",
    QUOTA_CONCURRENT = "offlineQuotaConcurrent",
    QUOTA_NEAR_FULL = "offlineQuotaNearFull",
    // 本月取回指示
    DELIVERY_TITLE = "offlineDeliveryTitle",
    DELIVERY_COMPACT = "offlineDeliveryCompact",
    DELIVERY_RULE = "offlineDeliveryRule",
    DELIVERY_RESETS = "offlineDeliveryResets",
    DELIVERY_EXHAUSTED = "offlineDeliveryExhausted",
    DELIVERY_NONE = "offlineDeliveryNone",
    SIGNED_OUT_TITLE = "offlineSignedOutTitle",
    SIGNED_OUT_BODY = "offlineSignedOutBody",
    SIGN_IN = "offlineSignIn",
    DISABLED_TITLE = "offlineDisabledTitle",
    DISABLED_BODY = "offlineDisabledBody",
    VIEW_PLANS = "offlineViewPlans",
    LOAD_FAILED_TITLE = "offlineLoadFailedTitle",
    RETRY = "offlineRetry",
    // 新建对话框
    CREATE_TITLE = "offlineCreateTitle",
    INPUT_PLACEHOLDER = "offlineInputPlaceholder",
    INPUT_HINT = "offlineInputHint",
    PICK_TORRENT = "offlinePickTorrent",
    TORRENT_REMOVE = "offlineTorrentRemove",
    TORRENT_TOO_LARGE = "offlineTorrentTooLarge",
    TORRENT_UNREADABLE = "offlineTorrentUnreadable",
    TORRENT_IGNORED = "offlineTorrentIgnored",
    INVALID_LINE = "offlineInvalidLine",
    INVALID_MORE = "offlineInvalidMore",
    INVALID_SEGMENTED = "offlineInvalidSegmented",
    START = "offlineStart",
    SUMMARY_CREATED = "offlineSummaryCreated",
    SUMMARY_INSTANT = "offlineSummaryInstant",
    SUMMARY_EXISTING = "offlineSummaryExisting",
    SUMMARY_FAILED = "offlineSummaryFailed",
    SUMMARY_SEPARATOR = "offlineSummarySeparator",
    SUMMARY_WITH_REASON = "offlineSummaryWithReason",
    // 任务列表工具栏与列
    FILTER_ALL = "offlineFilterAll",
    FILTER_ACTIVE = "offlineFilterActive",
    FILTER_DONE = "offlineFilterDone",
    FILTER_FAILED = "offlineFilterFailed",
    FILTER_LABEL = "offlineFilterLabel",
    LAYOUT_LIST = "offlineLayoutList",
    LAYOUT_GRID = "offlineLayoutGrid",
    COL_NAME = "offlineColName",
    COL_RETENTION = "offlineColRetention",
    LOAD_MORE = "offlineLoadMore",
    EMPTY_TITLE = "offlineEmptyTitle",
    EMPTY_BODY = "offlineEmptyBody",
    EMPTY_FILTER_TITLE = "offlineEmptyFilterTitle",
    EMPTY_FILTER_BODY = "offlineEmptyFilterBody",
    // 阶段与徽标
    PHASE_QUEUED = "offlinePhaseQueued",
    PHASE_PROBING = "offlinePhaseProbing",
    PHASE_FETCHING = "offlinePhaseFetching",
    PHASE_UPLOADING = "offlinePhaseUploading",
    PHASE_FINALIZING = "offlinePhaseFinalizing",
    PHASE_DONE = "offlinePhaseDone",
    PHASE_FAILED = "offlinePhaseFailed",
    PHASE_CANCELED = "offlinePhaseCanceled",
    PHASE_UNKNOWN = "offlinePhaseUnknown",
    CACHE_HIT = "offlineCacheHit",
    FETCHED_COUNT = "offlineFetchedCount",
    CREATED_AT = "offlineCreatedAt",
    SIZE_OF = "offlineSizeOf",
    RETENTION_IN = "offlineRetentionIn",
    RETENTION_SOON = "offlineRetentionSoon",
    SPAN_DAYS = "offlineSpanDays",
    FINISHED_AT = "offlineFinishedAt",
    ELAPSED = "offlineElapsed",
    AVG_SPEED = "offlineAvgSpeed",
    INFO_SOURCE = "offlineInfoSource",
    INFO_FINISHED = "offlineInfoFinished",
    INFO_ELAPSED = "offlineInfoElapsed",
    INFO_AVG_SPEED = "offlineInfoAvgSpeed",
    SOURCE_HTTP = "offlineSourceHttp",
    SOURCE_MAGNET = "offlineSourceMagnet",
    SOURCE_TORRENT = "offlineSourceTorrent",
    // 任务失败原因（云端错误码）
    TASK_ERROR_CONTENT_BLOCKED = "offlineTaskErrorContentBlocked",
    TASK_ERROR_QUOTA = "offlineTaskErrorQuota",
    TASK_ERROR_ACCOUNT_DISABLED = "offlineTaskErrorAccountDisabled",
    TASK_ERROR_FETCH_FAILED = "offlineTaskErrorFetchFailed",
    TASK_ERROR_SOURCE_INVALID = "offlineTaskErrorSourceInvalid",
    TASK_ERROR_STALLED = "offlineTaskErrorStalled",
    TASK_ERROR_GENERIC = "offlineTaskErrorGeneric",
    TASK_ERROR_SOURCE_UNREACHABLE = "offlineTaskErrorSourceUnreachable",
    TASK_ERROR_SOURCE_UNSUPPORTED = "offlineTaskErrorSourceUnsupported",
    TASK_ERROR_SOURCE_NEEDS_CONTEXT = "offlineTaskErrorSourceNeedsContext",
    // 失败后重试期间的行内说明
    RETRY_WAITING = "offlineRetryWaiting",
    RETRY_WAITING_IN = "offlineRetryWaitingIn",
    RETRYING = "offlineRetrying",
    // 视频 + 音频分轨
    TRACK_PAIR = "offlineTrackPair",
    TRACK_PAIR_NOTE = "offlineTrackPairNote",
    // 行操作与对话框
    FETCH = "offlineFetch",
    DETAILS = "offlineDetails",
    MORE = "offlineMore",
    COPY_SOURCE = "offlineCopySource",
    COPIED = "offlineCopied",
    DELETE_TITLE = "offlineDeleteTitle",
    DELETE_BODY = "offlineDeleteBody",
    DELETED = "offlineDeleted",
    // 多选与批量操作
    SELECTED_COUNT = "offlineSelectedCount",
    CLEAR_SELECTION = "offlineClearSelection",
    DELETE_MANY_TITLE = "offlineDeleteManyTitle",
    DELETE_MANY_BODY = "offlineDeleteManyBody",
    DELETED_MANY = "offlineDeletedMany",
    DELETE_PARTIAL = "offlineDeletePartial",
    COPIED_MANY = "offlineCopiedMany",
    FETCH_TITLE = "offlineFetchTitle",
    DETAILS_TITLE = "offlineDetailsTitle",
    FILES_SELECTED = "offlineFilesSelected",
    FILES_TOTAL = "offlineFilesTotal",
    FILES_COUNT = "offlineFilesCount",
    SELECT_ALL = "offlineSelectAll",
    SELECT_NONE = "offlineSelectNone",
    FILE_NOT_READY = "offlineFileNotReady",
    FILE_READY = "offlineFileReady",
    FILE_FETCHED = "offlineFileFetched",
    SAVE_TO = "offlineSaveTo",
    DEFAULT_DIR = "offlineDefaultDir",
    CHANGE_DIR = "offlineChangeDir",
    FETCH_CONFIRM = "offlineFetchConfirm",
    NO_FILES = "offlineNoFiles",
    GROUP_NOTE = "offlineGroupNote",
    FETCH_STARTED = "offlineFetchStarted",
    FETCH_EXISTING = "offlineFetchExisting",
    FETCH_FAILED = "offlineFetchFailed",
    VIEW_DOWNLOADS = "offlineViewDownloads",
    VIEW_TASKS = "offlineViewTasks",
    // 请求失败原因
    ERROR_SESSION_EXPIRED = "offlineErrorSessionExpired",
    ERROR_CLOUD_UNREACHABLE = "offlineErrorCloudUnreachable",
    ERROR_RATE_LIMITED = "offlineErrorRateLimited",
    ERROR_DISABLED = "offlineErrorDisabled",
    ERROR_QUOTA_EXCEEDED = "offlineErrorQuotaExceeded",
    ERROR_SOURCE_INVALID = "offlineErrorSourceInvalid",
    ERROR_DELIVERY_UNAVAILABLE = "offlineErrorDeliveryUnavailable",
    ERROR_CONTENT_BLOCKED = "offlineErrorContentBlocked",
    ERROR_NOT_READY = "offlineErrorNotReady",
    ERROR_NOT_FOUND = "offlineErrorNotFound",
    ERROR_SOURCE_UNSUPPORTED = "offlineErrorSourceUnsupported",
    ERROR_DELIVERY_DAILY_EXCEEDED = "offlineErrorDeliveryDailyExceeded",
}

/// 提交快捷键的显示名（填进 `offlineInputHint` 的 `{shortcut}`）。
#[cfg(target_os = "macos")]
pub(crate) const SUBMIT_SHORTCUT: &str = "\u{2318}\u{21b5}";
#[cfg(not(target_os = "macos"))]
pub(crate) const SUBMIT_SHORTCUT: &str = "Ctrl+Enter";

/// 复用的共享键：取消、关闭、删除与通用失败回退。
pub(crate) const CANCEL: &str = "cancel";
pub(crate) const CLOSE: &str = "close";
pub(crate) const DELETE: &str = "delete";
pub(crate) const ACTION_FAILED: &str = "localServiceActionFailed";
pub(crate) const STALE_NOTICE: &str = "localServiceDisconnected";
/// 列表表头与时长单位复用下载页的共享键。
pub(crate) const COL_SIZE: &str = "colSize";
pub(crate) const COL_STATUS: &str = "colStatus";
pub(crate) const COL_SPEED: &str = "colSpeed";
pub(crate) const COL_ETA: &str = "colEta";
pub(crate) const SPAN_HOURS: &str = "etaHours";
pub(crate) const SPAN_MINUTES: &str = "etaMinutes";
pub(crate) const SPAN_SECONDS: &str = "etaSeconds";

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};

    use super::*;

    fn catalog(json: &str) -> serde_json::Map<String, serde_json::Value> {
        serde_json::from_str(json).unwrap()
    }

    fn present(catalog: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
        catalog
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    }

    #[test]
    fn every_key_has_english_and_chinese_text() {
        let en = catalog(include_str!("../../../assets/i18n/en.json"));
        let zh = catalog(include_str!("../../../assets/i18n/zh.json"));
        let mut keys: Vec<&str> = ALL.to_vec();
        keys.extend([
            CANCEL,
            CLOSE,
            DELETE,
            ACTION_FAILED,
            STALE_NOTICE,
            COL_SIZE,
            COL_STATUS,
            COL_SPEED,
            COL_ETA,
            SPAN_HOURS,
            SPAN_MINUTES,
            SPAN_SECONDS,
        ]);
        for key in keys {
            assert!(present(&en, key), "en.json missing {key}");
            assert!(present(&zh, key), "zh.json missing {key}");
        }
    }

    #[test]
    fn keys_are_unique() {
        let unique: HashSet<&str> = ALL.iter().copied().collect();
        assert_eq!(unique.len(), ALL.len());
    }

    #[test]
    fn placeholders_match_between_languages() {
        fn placeholders(text: &str) -> BTreeSet<String> {
            let mut found = BTreeSet::new();
            let mut rest = text;
            while let Some(open) = rest.find('{') {
                let Some(close) = rest[open..].find('}') else {
                    break;
                };
                found.insert(rest[open + 1..open + close].to_owned());
                rest = &rest[open + close + 1..];
            }
            found
        }
        let en = catalog(include_str!("../../../assets/i18n/en.json"));
        let zh = catalog(include_str!("../../../assets/i18n/zh.json"));
        for key in ALL {
            let en_text = en.get(*key).and_then(|v| v.as_str()).unwrap_or_default();
            let zh_text = zh.get(*key).and_then(|v| v.as_str()).unwrap_or_default();
            assert_eq!(placeholders(en_text), placeholders(zh_text), "{key}");
        }
    }
}
