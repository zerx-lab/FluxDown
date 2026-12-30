// 来源：web/src（任务列表、筛选排序、分组、编辑、详情与远程命令的纯模型）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  STATE_RANK, PROTOCOL_LABEL, localKey, remoteKey, isLocalKey, taskIdOfKey, PLUGIN_ERROR_PREFIX, urlHost,
  detectProtocol, extensionOf, stateOfStatus, isSeeding, canPause, canResumeSeeding, isBrowserOnlyUrl,
  parseTimestampSecs, buildLocalView, buildRemoteView, shareUrl, copyableShareUrl, sourceSite, sourcePageUrl,
  knownRecording, isRecording, activeTransfers, formatBytes, formatDateTime, MAX_ETA_SECS, percentLabel,
} from "../../../web/src/pages/downloads/model/task";
export type {
  TaskState, TaskProtocol, TaskSource, RowKey, DownloadTaskView,
} from "../../../web/src/pages/downloads/model/task";

export {
  POST_ONLY_ENDPOINT_MESSAGE, POST_ONLY_RESUME_MESSAGE, BROWSER_ONLY_RESUME_MESSAGE,
  BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE, UNEXPECTED_HTML_PREFIX, HTML_RESPONSE_CHANGED_MESSAGE, taskErrorKey,
  localizeTaskError,
} from "../../../web/src/pages/downloads/model/taskError";

export {
  isBtUrl, isReplaceableUrl, taskRecoverySource, canEditTaskProxy, isValidTaskProxyUrl, canRename,
  canChangeUrl, canChangeSegments, canVerifyIntegrity, canSetPiecePicking, pieceOrder, pieceOrderTargets,
  pieceSequentialParams, pieceOptionAllOn, pieceEndsParams, canForceRecheck, singleLocalBt, canMoveStorage,
  canSetTaskLimits, canSetSuperSeeding, superSeedingAllOn, superSeedingTargets, limitKibText, parseLimitKib,
  taskLimitsParams, parseTaskSegments,
} from "../../../web/src/pages/downloads/model/taskEdit";
export type {
  BrowserRecoverySource, PieceOrder, TaskLimitsBuild,
} from "../../../web/src/pages/downloads/model/taskEdit";

export {
  taskEditValues, taskEditPatch, hasTaskEditChanges,
} from "../../../web/src/pages/downloads/model/taskEditPatch";
export type { TaskEditValues } from "../../../web/src/pages/downloads/model/taskEditPatch";

export { taskInfoRow, taskInfoHeader, taskInfoText } from "../../../web/src/pages/downloads/model/taskInfo";
export type { TaskInfoRow, TaskInfoHeader } from "../../../web/src/pages/downloads/model/taskInfo";

export { canCopyUrls, canShareTorrent, torrentFileName } from "../../../web/src/pages/downloads/model/share";

export {
  remoteCan, planTaskCommand, REMOTE_FALLBACK_CONCURRENCY, remoteTaskIds, chunkIds, runRemoteCommands,
  summarizeRemote,
} from "../../../web/src/pages/downloads/model/batchPlan";
export type {
  LocalTaskAction, TaskCommandPlan, RemoteFailure, RemoteOutcome, RemoteCommandDeps, RemoteSummary,
} from "../../../web/src/pages/downloads/model/batchPlan";

export {
  BUILTIN_ALL_ID, BUILTIN_OTHER_ID, builtinDefaults, categoriesFromPreference, CategoryIndex, categoryLabel,
} from "../../../web/src/pages/downloads/model/categories";
export type { CategoryRule } from "../../../web/src/pages/downloads/model/categories";

export { SidebarCounts } from "../../../web/src/pages/downloads/model/counts";

export {
  currentDeviceId, otherDevices, mergeDevices, visibleRemoteTasks, countByTargetDevice,
} from "../../../web/src/pages/downloads/model/devices";
export type { DeviceEntry } from "../../../web/src/pages/downloads/model/devices";

export { flattenDirectories } from "../../../web/src/pages/downloads/model/directoryTree";
export type {
  DirectoryItem, DirectoryKind, DirectoryRow,
} from "../../../web/src/pages/downloads/model/directoryTree";

export {
  STATUS_FILTERS, statusMatches, FILTER_ALL, filterMatches, LOCAL_DEVICE, SELECTION_ALL, selectionMatches,
  selectsEverything, sameSelection, SIDEBAR_SECTION_PREFS,
} from "../../../web/src/pages/downloads/model/filters";
export type {
  DownloadStatusFilter, DownloadFilter, SidebarSelection,
} from "../../../web/src/pages/downloads/model/filters";

export {
  contentBucket, rowIndexOfKey, keysInVisualSpan, selectedTaskViewsInOrder, groupRowKey, dirCollapseKey,
  buildVisibleRows, groupRowsByDirectory, dominantCategory, groupsMatchingQuery, selectGroupOnClick,
  groupFullySelected, groupCheckState, selectionIsGroup,
} from "../../../web/src/pages/downloads/model/groupRows";
export type {
  BucketInfo, BucketRow, GroupFolderRow, MemberRow, DirRow, DirectoryHeaderRow, VisibleRow, VisibleRowsInput,
  VisibleRows, GroupSelectionResult, GroupSelectionState,
} from "../../../web/src/pages/downloads/model/groupRows";

export {
  emptyGroupCounts, addToCounts, countsState, anyActive, anyResumable, makeAggregate, aggregateOf, memberDir,
  displayName, compressPath, flatten, groupSortView, folderAnchorMember, SPARKLINE_MAX_BARS, sparklineSample,
  sparklineHeight,
} from "../../../web/src/pages/downloads/model/groupTree";
export type {
  GroupCounts, GroupAggregate, TreeMember, TreeRow, GroupProxy,
} from "../../../web/src/pages/downloads/model/groupTree";

export { RowEngine } from "../../../web/src/pages/downloads/model/rowEngine";
export type {
  TaskRow, GroupTally, RowEngineInput, HoldClock, RowSnapshot,
} from "../../../web/src/pages/downloads/model/rowEngine";

export {
  POINTER_HOLD_MS, DYNAMIC_HOLD_MS, isDynamicSortKey, pointerActivity, notePointerActivity, isHolding,
  holdExpiresAt,
} from "../../../web/src/pages/downloads/model/rowOrder";
export type { HoldInput } from "../../../web/src/pages/downloads/model/rowOrder";

export { composeSources, formatPercent } from "../../../web/src/pages/downloads/model/sourceComposition";
export type {
  SourceKind, SourceSlice, SourceComposition, SourceBytesInput,
} from "../../../web/src/pages/downloads/model/sourceComposition";

export {
  VIEW_PREFS_KEY, HIDE_TASK_SOURCE_PREF, GROUP_BY_OPTIONS, SORT_KEY_OPTIONS, ALL_COLUMNS, COLUMN_LABEL_KEY,
  MIN_WIDTH, MAX_COLUMN_WIDTH, FILE_NAME_MAX_WIDTH, COLUMN_SORT_KEY, DEFAULT_SIDEBAR_WIDTH,
  SIDEBAR_WIDTH_RANGE, DETAIL_SIZE_RANGE, defaultViewPrefs, parseViewPrefs, resolveColumns, toColumnPrefs,
  defaultSortDir, nextHeaderSort, smartTier, compareNatural, compareViews, DATE_BUCKET_ORDER, dateBucketOf,
  stateGroupKey, matchesQuery,
} from "../../../web/src/pages/downloads/model/viewPrefs";
export type {
  ViewDensity, ViewGroupBy, ViewSortKey, SortDir, DetailPlacement, ColumnKind, ColumnPref, HeaderAlign,
  ViewPrefs, ResolvedColumn, DateBucket,
} from "../../../web/src/pages/downloads/model/viewPrefs";

export {
  stateLabel, kindLabel, STATUS_TEXT, taskStatusClass, seedingUploadLabel, formatEta, downloadStateLabel,
  statusCodeLabel, statusLabel, statusDetail, relaxedMeta, shownSourceSite, fileCellMeta, cardMeta,
} from "../../../web/src/pages/downloads/table/text";
export type { Translate } from "../../../web/src/pages/downloads/table/text";

export {
  BT_FILES_POLL_MS, PRIORITY_LEVELS, priorityLevel, priorityRaw, priorityLabelKey, targetLevel,
  priorityChanges, leavesNothingToDownload, applyChanges, progressFraction, progressPercentText,
  splitFilePath, NAME_TAIL_CHARS, pathEllipsisParts, EMPTY_FILE_SELECTION, clickSelection, pruneSelection,
  targetsFor, renameTarget,
} from "../../../web/src/pages/downloads/detail/btFiles";
export type {
  PriorityLevel, TargetLevel, FileSelection,
} from "../../../web/src/pages/downloads/detail/btFiles";

export {
  BT_STATUS_POLL_MS, MAX_PEER_ROWS, relativeSpan, nextAnnounceText, lastOkText, trackerStatusKey, TRACKER_DOT,
  TRACKER_TEXT, showNoneWorking, dhtRow, dhtNodesText, countText, trackerStatsItems, webSeedStateKey,
  infoHashV2, mapTrackerRows, TRACKER_FILTERS, trackerCounts, trackerView, nextTrackerSort, splitMiddle,
  TRACKER_STATS_MIN_WIDTH, trackerLayout, trackerMessageColumn, btTaskRunning, btMetadataReady, peerLayout,
  peerColumns, transportLabel, hasGuardData, mapPeerRows, peersEmptyKey,
} from "../../../web/src/pages/downloads/detail/btStatus";
export type {
  RelativeUnit, DhtRowView, TrackerRow, TrackerFilter, TrackerSortKey, TrackerSort, TrackerCounts,
  TrackerLayout, PeerColumn, PeerLayout, PeerRow,
} from "../../../web/src/pages/downloads/detail/btStatus";

export {
  isFuture, normalizeEd2kStatus, phaseKey, kadPhaseKey, serverStatusKey, peerOriginKey, peerStateLabel,
  peerStateTone, MAX_ED2K_SOURCES, MAX_SOURCES_OPTIONS, normalizeMaxSources, mapEd2kPeers, partsText,
  ed2kLayout, ed2kPeerColumns, mapEd2kServers, kadView,
} from "../../../web/src/pages/downloads/detail/ed2kStatus";
export type {
  PeerStateLabel, Ed2kPeerRow, Ed2kPeerColumn, Ed2kLayout, Ed2kServerRow,
} from "../../../web/src/pages/downloads/detail/ed2kStatus";

export {
  SEED_DEFAULT_TEXT, formatRatio, parseRatio, parseMinutes, isFieldValid, loadSeedLimit, seedLimitToSend,
} from "../../../web/src/pages/downloads/detail/seedLimits";
export type {
  SeedMode, SeedLimitKind, SeedLimitField,
} from "../../../web/src/pages/downloads/detail/seedLimits";

export {
  uploadLimitText, isUploadValid, uploadLimitToSend,
} from "../../../web/src/pages/downloads/detail/seedUpload";

export { clockText, pointElapsedSecs, niceCeil } from "../../../web/src/pages/downloads/detail/speedChart";

export { ActivityFeed } from "../../../web/src/pages/downloads/detail/activityFeed";

export {
  collectFileConflicts, conflictTaskIds, bulkActions, earliestDeadline, hasUndismissed,
} from "../../../web/src/pages/downloads/dialogs/fileConflict";
export type { FileExistsKind, FileConflict } from "../../../web/src/pages/downloads/dialogs/fileConflict";

export {
  formatBytes as formatDialogBytes, queueLabel, queueLabelById, mapEngineError, baseName,
} from "../../../web/src/pages/downloads/dialogs/utils";

export { RESCAN_MIN_INTERVAL_MS, RescanThrottle } from "../../../web/src/lib/rescanThrottle";
export type { RescanDecision } from "../../../web/src/lib/rescanThrottle";

export { btRouteLabel, transferRouteLabel } from "../../../web/src/lib/taskRoute";
