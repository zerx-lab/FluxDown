// 来源：web/src（文件大小 / 哈希 / 路径 / 图标包、保存目录与分类路由、BT 文件选择、UUID）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  setFileSizeUnitsSource, getFileSizeUnits, byteUnitFor, byteUnit,
} from "../../../web/src/lib/fileSizeUnits";
export type { FileSizeUnits } from "../../../web/src/lib/fileSizeUnits";

export {
  HASH_ALGORITHM_LABELS, expectedHashLength, isExpectedHash, hashAlgorithmLabel, fileHashMatchesChecksum,
  fileHashVerificationMatch, fileHashDisplay,
} from "../../../web/src/lib/fileHash";

export { splitPathTail } from "../../../web/src/lib/pathDisplay";

export { sha256, sha256Hex } from "../../../web/src/lib/sha256";

export { randomUuid } from "../../../web/src/lib/uuid";

export {
  FILE_KINDS, fileKindOf, ICON_PACK_FORMAT, ICON_PACK_SCHEMA_VERSION, MAX_SVG_BYTES, MAX_ICONS, iconVariant,
  matchedIcon, defaultIcon, isPackRef, svgIsSafe, parseIconPack,
} from "../../../web/src/lib/icon-pack/pack";
export type {
  FileKind, DiagnosticKind, Diagnostic, IconPackParseError, IconMode, IconSvg, PackIcon, PackMeta, IconPack,
  ParseResult,
} from "../../../web/src/lib/icon-pack/pack";

export { sanitizeCategoryDirName, categoryDirUnder } from "../../../web/src/lib/category-dir";

export {
  routeFromCategories, routeFromPreference, routeFollows, routeBaseDir, compileWildcard, wildcardMatches,
  routeSaveDir, LAST_CATEGORY_MODE_PREF, categoryModeFromPreference, categoryModePreference,
  pickableCategories, matchedCategory, dirUntouched, autoFollowDir, modeDir, eligibleRoute,
} from "../../../web/src/lib/categoryRoute";
export type { CategoryPickMode } from "../../../web/src/lib/categoryRoute";

export {
  SAVE_DIR_HISTORY_PREF, SAVE_DIR_HISTORY_ENABLED_PREF, SAVE_DIR_HISTORY_LIMIT, readSaveDirHistory,
  recordSaveDir, CATEGORY_SAVE_DIR_HISTORY_PREF, readCategorySaveDirHistory, recordCategorySaveDir,
  saveDirChoices,
} from "../../../web/src/lib/saveDirHistory";

export {
  btCategoryClassifier, btFileMatches, btSelectionSaveDir, btSelectionName, btSelectionCanConfirm,
  btExtension, btCategory, buildBtTree, nextBtSort, btTreeView, btSelectionStats, btCheckState, btSetMany,
  btRangeSelection,
} from "../../../web/src/pages/downloads/dialogs/btSelection";
export type {
  BtCategory, BtSortColumn, BtSortDirection, BtSort, BtFilter, BtDirectory, BtTreeRow,
} from "../../../web/src/pages/downloads/dialogs/btSelection";
