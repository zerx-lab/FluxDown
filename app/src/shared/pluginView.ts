// 来源：web/src（插件贡献点推导、`fluxdown.*` 桥接与权限检查、可移植视图会话、能力声明与审计批量上报），
// 以及插件界面与宿主契约的类型（packages/plugin-ui）。只转发具名导出，不写逻辑；app 侧代码不得绕过本目录直接导入 web/src。

export {
  pluginUsable, activityViews, windowViews, pluginRouteId, parsePluginRouteId, viewRoutes, deriveDetailTabs,
  settingsViewOf, activeSettingsViewOf, authViewOf, activeAuthViewOf, hasPluginSettings, deriveTaskCommands,
  derivePaletteCommands,
} from "../../../web/src/pages/plugins/contributionsCore";
export type { PluginViewRef, PluginDetailTab, PluginCommandRef } from "../../../web/src/pages/plugins/contributionsCore";

export { HOST_POSTS, callErrorText, externalUrl, handleCall, handlePost } from "../../../web/src/pages/plugins/nsh/bridge";
export type { BridgeHost } from "../../../web/src/pages/plugins/nsh/bridge";

export { ViewHub, PortableSession, viewError, frameRevisions } from "../../../web/src/pages/plugins/view/viewSession";
export type {
  SessionPhase as ViewPhase, ViewSessionState, ViewTarget, ViewHostDeps,
} from "../../../web/src/pages/plugins/view/viewSession";

export { pluginGrants } from "../../../web/src/pages/plugins/nsh/capabilities";

export { createPluginAudit } from "../../../web/src/pages/plugins/nsh/auditQueue";
export type { PluginAudit } from "../../../web/src/pages/plugins/nsh/auditQueue";

export type {
  PluginParams, PortableFrame, ThemeSnapshot, ToastLevel, ViewEvent as PortableViewEvent,
} from "../../../packages/plugin-ui/src/protocol";
