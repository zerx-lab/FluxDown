// 来源：web/src（应用内更新：状态文案、手动升级说明与可用操作判定）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  updateLineText, manualReasonKey, failureKey, portableRecovery, downloadPercent, statusLine, manualLine, canInstall,
  canCancel, manualUrl, bannerVisible, versionBadge,
} from "../../../web/src/lib/updateView";
export type { UpdateLine, VersionBadge } from "../../../web/src/lib/updateView";
