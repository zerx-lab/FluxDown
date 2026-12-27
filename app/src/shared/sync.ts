// 来源：web/src（云同步范围、待处理、状态与成员键）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, PLUGINS_SCOPE, PLUGIN_SETTINGS_SCOPE, COLLECTION_SCOPES,
  MEMBER_SEGMENT_LEN, syncMemberKey, collectionScopeOf,
} from "../../../web/src/lib/syncMember";

export {
  KNOWN_GROUP_IDS, groupLabelKey, camelKey, humanizeField, humanizeKey, itemText, keyText, isSwitchable,
  groupToggleState, groupToggleRequest, GROUP_STATE_BADGES, scopeSummary, unavailableReasonKey, settledBadge,
  DEFAULT_COLLECTION_POLICY, hasCredentialsToggle, collectionPolicy, filterScope, scopeItemIndex,
  findScopeItem, pendingActions, canDeclareUrlNoCredentials, fillFieldLabel,
  PENDING_ACTION_KEYS, credentialValues, acceptParams, BULK_ACTION_KEYS, HISTORY_CHANGE_KEYS, pluginSyncKeys,
  pluginToggleView, hasSyncableSettings, rowSyncItem, syncedMember, credentialDrafts, prefillInputs,
  consentPending, pinPlugins, hostDeviceName,
} from "../../../web/src/pages/settings/sections/account/syncScope";
export type {
  SyncGroupToggle, ToggleRequest, SyncBadgeTone, SyncBadge, SyncScopeSummary, PendingAction, CredentialValues,
  PluginSyncKeys, PluginToggleView, ConsentPending,
} from "../../../web/src/pages/settings/sections/account/syncScope";

export { syncPhase } from "../../../web/src/pages/settings/sections/account/syncPhase";
export type { SyncPhase } from "../../../web/src/pages/settings/sections/account/syncPhase";

export { syncStateText } from "../../../web/src/pages/settings/sections/account/syncSubtitle";

export {
  outdatedDevicesText, syncVersionNotices,
} from "../../../web/src/pages/settings/sections/account/syncVersion";
export type { SyncVersionNotice } from "../../../web/src/pages/settings/sections/account/syncVersion";
