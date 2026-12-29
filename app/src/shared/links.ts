// 来源：web/src（新建下载：链接 / aria2c / 磁力解析、草稿与请求、下发目标、清单、本地做种）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  emptyHints, hintsEqual, rustTrim, startsWithLink, isMirrorable, commandArgs, joinContinuations, outFileName,
  normalizeChecksum, parseCommand, planFieldFill, emptyTracking, applyHints,
} from "../../../web/src/pages/downloads/dialogs/aria2c";
export type {
  RequestHints, Aria2cCommand, FieldFill, ParsedInput, HeaderRowLike, FillTracking, FillResult,
} from "../../../web/src/pages/downloads/dialogs/aria2c";

export {
  captureEntry, batchExportRow, downloadFileName, activeRename, captureNameSuggestions, preflightFileName,
  draftPreflight, checkDraftPreflight, parseEntries, parseInput, URL_RANGE_LIMIT, parseManualInput, parseFlvInput, recordingFileName,
  entryToText, parseUrlDraft, editUrlDraft, removeDraftUrls, appendLiteralEntries, PROXY_CHOICES, proxyWire,
  manualProxyUrl, UA_PRESETS, UA_PRESET_DEFAULT, UA_PRESET_CUSTOM, UA_PRESET_KEYS, detectUaPreset,
  uaPresetValue, THREAD_PRESETS, MAX_THREADS, threadChoiceFromSegments, customSegments, HASH_ALGORITHMS,
  DEFAULT_HASH_ALGORITHM, checksumSpec, capturedReferrer, buildRequests, buildBatch, dispatchInput,
  captureResolveParams, isHttpUrl, isMagnetUrl,
} from "../../../web/src/pages/downloads/dialogs/model";
export type {
  UrlEntry, RenameDraft, ManualInput, UrlDraft, ProxyChoice, ThreadChoice, DraftOptions,
} from "../../../web/src/pages/downloads/dialogs/model";

export {
  LOCAL_TARGET, buildRemoteTargets, resolveTargetValue, resolveDownloadDestination, captureAllowsRemote,
  isRoutedCapture, markUnsentCaptures, captureContextUnavailable, reconcileCaptures, localCaptureSaveDir,
  inferredDestinationStillApplies, captureGroup, remainingCaptureGroups, dispatchRoute, checkRemoteSaveDir,
  pathExample, routedCaptureParams, remoteDispatchParams, linkDispatchParams, dispatchSequentially,
} from "../../../web/src/pages/downloads/dialogs/target";
export type {
  RemoteTarget, CaptureDeliveryEvidence, SaveDirCheck,
} from "../../../web/src/pages/downloads/dialogs/target";

export {
  manifestFileExtension, manifestExtensionLabel, manifestIsSearching, manifestItemVisible,
  manifestIsPreviewableUrl, manifestTopExtensions, manifestRowsAt, manifestDirRowCheckState,
  manifestDirFileIds, manifestToggleDirSubtree, manifestUpPath, manifestSelectAllVisible,
  manifestInvertVisibleSelection, manifestSelectionStat, manifestTotalSize, manifestDefaultGroupName,
  manifestSourceHost, manifestAdvancedOptionsDirty, manifestEffectiveHeaders, buildManifestGroupItems,
  manifestExportRows, buildManifestBreadcrumb,
} from "../../../web/src/pages/downloads/dialogs/manifest";
export type {
  ManifestVisibilityFilter, ManifestExtChip, ManifestSortKey, ManifestDirRow, ManifestFileRow, ManifestRow,
  ManifestRowsResult, ManifestRowsAtParams, ManifestCheckState, ManifestDirFileIdsParams,
  ManifestToggleDirSubtreeParams, ManifestSelectionStat, ManifestHeaderEntry, ManifestAdvancedOptions,
  ManifestCrumbKind, ManifestCrumbSegment, ManifestBreadcrumbModel, ManifestBreadcrumbParams,
} from "../../../web/src/pages/downloads/dialogs/manifest";

export {
  IMPORT_CHUNK_SIZE, runImport, importNotice,
} from "../../../web/src/pages/downloads/dialogs/importRunner";
export type {
  RetryState, ImportProgress, ItemOutcome, ImportReport, ImportOptions, ImportNotice,
} from "../../../web/src/pages/downloads/dialogs/importRunner";

export {
  defaultPluginIdentity, buildPluginOutcome, candidateTitle,
} from "../../../web/src/pages/downloads/dialogs/pluginChoice";

export {
  SEED_TORRENT_VERSIONS, SEED_PIECE_LENGTHS, pieceLengthLabel, SEED_LOCAL_FORM_DEFAULTS, trackerTierLines,
  buildSeedLocalParams, seedLocalFeedback,
} from "../../../web/src/pages/downloads/dialogs/seedLocal";
export type {
  SeedLocalForm, SeedLocalBuild, SeedLocalFeedback,
} from "../../../web/src/pages/downloads/dialogs/seedLocal";

export {
  MAX_TASK_SEGMENTS, HIGH_SEGMENTS_WARN_ABOVE, SEVERE_SEGMENTS_WARN_ABOVE, threadsRisk,
} from "../../../web/src/lib/threadsRisk";
export type { ThreadsRisk } from "../../../web/src/lib/threadsRisk";
