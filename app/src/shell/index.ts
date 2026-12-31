// 页面使用壳层的唯一入口。
export { browserAvailable, openInBrowser, openOutside, openPage, pageIcon, provideBrowser, setBrowserAvailable } from "./browser";
export { type CaptureOptions, openCapture, settleCapture } from "./capture";
export { type ConfirmOptions, confirm } from "./confirm";
export { folderName, isAppFolder } from "./folderName";
export { FolderRow, type FolderRowProps } from "./FolderRow";
export { FolderSheet, type FolderSheetProps } from "./FolderSheet";
export { type FolderHost, type FolderPicker, type FolderPickerOptions, localFolderProblem, useFolderPicker } from "./folderPicker";
export { HostBanner, hostProblem, HostUnreached } from "./HostBanner";
export { HostScoped, type PageHost, usePageHost } from "./HostScoped";
export { HostTag } from "./HostTag";
export { hostErrorText, needsPairing } from "./hostText";
export { showSettled } from "./notices";
export { OfflineNotice } from "./OfflineNotice";
export { lostRequestText, type OfflineReason, offlineReason } from "./offlineReason";
export { PasteButton, type PasteButtonProps } from "./PasteButton";
export { reasonOf } from "./reasonOf";
export { confirmHostUpdate, updateAppActions, updateMismatchedHost } from "./hostUpdate";
export { activeComputed, type PageDraft, useClosePage, usePageActive, usePageDraft, usePageLeave, usePageState } from "./page";
export {
  type CommandEntry,
  commandEntries,
  type FilePickerProps,
  type IntakeCheck,
  type IntakeProblem,
  type LinkFiles,
  type LinkFilesEntry,
  linkFiles,
  type LinkScheme,
  linkScheme,
  type NewTaskItem,
  type NewTaskSource,
  newTaskSources,
  type NewTaskNotice,
  type NewTaskNoticeProps,
  newTaskNotice,
  registerNewTaskNotice,
  type PickedFiles,
  registerCommand,
  registerCommandSource,
  registerLinkFiles,
  registerLinkScheme,
  registerNewTaskSource,
  registerResumeAllNote,
  registerRoute,
  registerSelection,
  registerSettingsPage,
  registerSettingsPart,
  registerSheet,
  registerTab,
  registerTaskAction,
  registerTaskActionSource,
  registerTaskBlock,
  registerTaskFilter,
  registerTaskNote,
  registerTaskSection,
  registerTaskSectionSource,
  registerTransferNote,
  type ResumeAllNote,
  type RouteComponent,
  resumeAllText,
  type RouteOptions,
  type SelectionEntry,
  type SelectionRequest,
  SETTINGS_GROUPS,
  type SettingsGroup,
  type SettingsKeyword,
  type SettingsPageEntry,
  settingsPage,
  settingsPages,
  settingsParts,
  type SheetComponent,
  type SheetControl,
  type SheetOptions,
  type TabEntry,
  type TaskActionEntry,
  type TaskActionPlace,
  type TaskActionState,
  type TaskBlock,
  type TaskFilterEntry,
  type TaskNote,
  type TaskSectionEntry,
  type TransferNote,
  taskAction,
  taskActions,
  taskBlock,
  taskFilters,
  taskMenu,
  taskNotes,
  taskSections,
  taskSwipe,
  transferNotes,
  type FeedProviderProps,
  feedProvider,
  registerFeedProvider,
} from "./registry";
export { router } from "./router";
export { type Route, type RouteName, type Routes, type Sheet, type SheetName, type Sheets, type TabKey, UPDATE_PAGE } from "./routes";
export { selections } from "./selections";
export { sheetShown } from "./sheets";
export { downloadsVisible } from "./stacks";
export { showSwitchFailure, switchHost } from "./switchHost";
export { type ToastOptions, toast } from "./toast";
export { useUnsaved } from "./unsaved";
export { appVisible } from "./visibility";
