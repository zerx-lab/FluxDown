// 来源：web/src（设置页规则：代理、站点请求头 / UA、BT 防吸血、eD2K、限速、账户与错误文案）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export { createConfigListPatcher } from "../../../web/src/lib/configList";
export type { ConfigListDeps, ConfigListPatcher } from "../../../web/src/lib/configList";

export {
  PROXY_RULES_KEY, RULE_ACTIONS, parseProxyRules, encodeProxyRules, newProxyRule, enabledRuleCount,
  displayEndpoint, manualEndpoint, upserted, moved, createProxyRulesWriter, routeLines, issueText,
} from "../../../web/src/lib/proxyRules";
export type { RuleMatch, RuleAction, ProxyRule, RouteLines } from "../../../web/src/lib/proxyRules";

export {
  SITE_REQUEST_HEADERS_KEY, parseSiteRequestHeaders, siteRequestHeadersDraft, siteRequestHeadersFields,
  updateSiteRequestHeaders, createSiteRequestHeadersWriter,
} from "../../../web/src/lib/siteRequestHeaders";
export type { SiteRequestHeadersRule } from "../../../web/src/lib/siteRequestHeaders";

export {
  SITE_USER_AGENT_RULES_KEY, parseSiteUserAgentRules, createSiteUserAgentRulesWriter,
} from "../../../web/src/lib/siteUserAgentRules";
export type { SiteUserAgentRule } from "../../../web/src/lib/siteUserAgentRules";

export {
  parseCidr, groupAddress, GUARD_DURATION_IDS, durationSecs, remainingNow, remainingParts,
  formatDurationParts, formatRemaining, EVIDENCE_FACT_KEYS, formatRatioMilli, formatPermille, evidenceFacts,
  GUARD_PAGE_SIZE, BT_GUARD_LAYERS_FILTER, BT_GUARD_RULE_FILTER, BT_GUARD_EVENT_KIND_FILTER,
  DEFAULT_ENTRY_FILTER, entriesQuery, DEFAULT_EVENT_FILTER, eventsQuery, pageCount, clampPage, chunkIds,
  evidenceQueries, canRemoveEntry, canWhitelistEntry, removableIds, cloudStatusKind, reportGate, reportActive,
  peerGuardView, peerFlagged, PEER_THROTTLE_SECS, peerCommandParams, isGuardChangedFrame,
  GUARD_COLUMNS_MIN_WIDTH, RemainingClock, countdownIntervalMs, reportSwitchDisabled,
} from "../../../web/src/lib/btGuard";
export type {
  CidrIssue, CidrCheck, GuardDurationId, RemainingUnit, EvidenceFactId, EvidenceFact, EntryFilter,
  EventFilter, CloudStatusKind, ReportGate, PeerSuspicion, PeerGuardAction, PeerGuardView, PeerGuardCommand,
} from "../../../web/src/lib/btGuard";

export {
  CLIENT_RULES_KEY, CLIENT_RULE_FIELDS, CLIENT_RULE_OPS, CLIENT_RULE_ACTIONS, CLIENT_RULE_WHENS,
  DEFAULT_BAN_MINUTES, MAX_BAN_MINUTES, MAX_CLIENT_RULES, MAX_VALUE_CHARS, MAX_REASON_CHARS, parseClientRules,
  encodeClientRules, validateClientRule, nextClientRuleId, newClientRule, upsertedClientRule,
  removedClientRule, movedClientRule, hasSameMatcher, banClientDraft, appendedBanClient,
  createClientRulesWriter,
} from "../../../web/src/lib/btGuardClientRules";
export type {
  ClientRule, ClientRuleField, ClientRuleOp, ClientRuleAction, ClientRuleWhen, ClientRuleIssue,
} from "../../../web/src/lib/btGuardClientRules";

export { emptyFeed, feedFor, feedReducer, feedLoading, FeedSeq } from "../../../web/src/lib/btGuardFeed";
export type { FeedState, FeedAction, MoreTicket } from "../../../web/src/lib/btGuardFeed";

export {
  ed2kIdKey, ed2kUpnpKey, ed2kUpnpFailureReason, ed2kUpnpStatusText, ed2kIdHintKey, ed2kIdCheckFailedText,
  parseHostPort, ed2kIdCheckParams, ed2kIdCheckOutcome, ed2kKadBootstrapParams, ed2kKadBootstrapFailedText,
  ed2kKadBootstrapOutcome, kadNodeStateKey, kadNodeOriginKey, kadNodeIdText, MAX_KAD_NODE_ROWS,
} from "../../../web/src/lib/ed2kNetwork";
export type {
  Ed2kIdCheckChoice, Ed2kIdCheckOutcome, Ed2kKadBootstrapOutcome,
} from "../../../web/src/lib/ed2kNetwork";

export {
  SPEED_LIMIT_RECENT_PREF, UPLOAD_LIMIT_RECENT_PREF, SPEED_LIMIT_RECENT_LIMIT, readSpeedLimitRecent,
  pushRecent,
} from "../../../web/src/lib/speedLimitRecent";

export {
  ACCESS_KEY_MIN_LEN, ACCESS_KEY_MAX_LEN, validateAccessKey, randomAccessKey,
} from "../../../web/src/lib/token-policy";
export type { AccessKeyIssue } from "../../../web/src/lib/token-policy";

export { UA_PRESETS } from "../../../web/src/lib/ua-presets";

export {
  localizedReleaseBody, stripVersionHeading, releaseDate, releaseNoteBlocks,
} from "../../../web/src/lib/releaseNotes";
export type { ReleaseNoteItem, ReleaseNoteBlock } from "../../../web/src/lib/releaseNotes";

export {
  cloudPresenceKnown, cloudConnectionLabelKey, devicePresenceKey, onlineDeviceCount, maxOnlineDevices,
  onlineLimitWaiting, canDisconnectDevice,
} from "../../../web/src/lib/cloud-presence";

export {
  RPC_ERROR_KEYS, rpcErrorKind, rpcErrorText, describeUploadError,
} from "../../../web/src/lib/rpcErrorText";
export type { RpcErrorKind } from "../../../web/src/lib/rpcErrorText";

export {
  REASON_KEYS, accountErrorKey, fillErrorField,
} from "../../../web/src/pages/settings/sections/account/errorText";
export type { AccountErrorContext } from "../../../web/src/pages/settings/sections/account/errorText";

export {
  PAIRING_CODE_LENGTH, normalizePairingCode, isPairingCodeComplete, localDeadlineMs, secondsUntil,
} from "../../../web/src/pages/settings/sections/account/pairing";

export {
  CAPTURE_DEVICE_RULES_PREF, normalizeRuleExtensions, parseCaptureDeviceRules, editCaptureDeviceRules,
} from "../../../web/src/pages/settings/sections/download/captureDeviceRule";

export type { Params, TFunction } from "../../../web/src/i18n/types";

export {
  SYNCED_PREF_KEYS, DAEMON_SYNC_KEYS, daemonSyncKey, prefSyncKey, normalizeDaemonValue, daemonWireToJson,
  resolveDaemonOverlay,
} from "../../../web/src/lib/settingsCatalog";

export { listEntries, listToStored } from "../../../web/src/pages/settings/sections/subscription/listFormat";
export type { ListFormat } from "../../../web/src/pages/settings/sections/subscription/listFormat";
export { classifyRefresh } from "../../../web/src/pages/settings/sections/subscription/refreshStatus";
export type { RefreshStatus } from "../../../web/src/pages/settings/sections/subscription/refreshStatus";
export { PORT_STATUS_POLL_MS, portMappingSegments, portSegmentText } from "../../../web/src/pages/settings/sections/bt/portStatus";
export { btProxyHint } from "../../../web/src/pages/settings/sections/proxy/btProxy";
