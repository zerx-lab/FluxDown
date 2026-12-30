// 来源：web/src（RSS 过滤、剧集名、展示、来源类型、订阅表单与条目请求的分页分批）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  rejectReasonKey, parseSize, formatSize, normalizedSeries, episodeKey, compileEngineRegex, compileRule, evaluate,
  previewRule, ruleOf, sourceDisplayName,
} from "../../../web/src/pages/rss/filter";
export type {
  RssRejectReason, RssFilterRule, CompiledRssRule, RssVerdict, RssPreviewRow,
} from "../../../web/src/pages/rss/filter";

export {
  DEFAULT_INTERVAL_MINUTES, DEFAULT_MAX_PER_FETCH, dateText, bytesText, effectiveInterval, intervalLabel,
  sourceError, sourceStatusLine, encodeTaskState, TASK_STATE_UNKNOWN, commonStatusKey, visibleIndices, queueLabel,
} from "../../../web/src/pages/rss/format";
export type { LinkedTaskStates } from "../../../web/src/pages/rss/format";

export { actOnItems, loadItems } from "../../../web/src/pages/rss/itemRequests";

export {
  BUILTIN_PROVIDER_ID, isDirectoryProvider, normalizeProviderId, providerChoices, validateProviderConfig,
} from "../../../web/src/pages/rss/provider";
export type { ProviderKind, ProviderChoice } from "../../../web/src/pages/rss/provider";

export {
  SOURCE_SORT_OPTIONS, SOURCE_FILTER_OPTIONS, defaultSortDir, supportsSortDir, sourceSortLabelKey,
  sourceFilterLabelKey, visibleSources, DEFAULT_RSS_VIEW_PREFS, parseRssViewPrefs,
} from "../../../web/src/pages/rss/sourceView";
export type {
  SourceSortKey, SourceSortDir, SourceStatusFilter, RssViewPrefs,
} from "../../../web/src/pages/rss/sourceView";

export {
  initialSourceForm, intervalChoices, validateRequestOf, sameValidateRequest, validateRequestIssue,
  filterRuleOf, buildSourceInput,
} from "../../../web/src/pages/rss/sourceForm";
export type { SourceFormTab, SourceForm, SourceInputResult } from "../../../web/src/pages/rss/sourceForm";
