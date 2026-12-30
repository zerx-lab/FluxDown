// 插件界面要应用做的事：跳转、提示、打开链接、写剪贴板。
import { untracked } from "nsh";
import { native } from "../../../bridge";
import { openOutside, reasonOf, router, settingsPage, toast } from "../../../shell";
import { activityViews, parsePluginRouteId, type ToastLevel } from "../../../shared/pluginView";
import { NAV_BUILTIN_TARGETS } from "../../../shared/protocol";
import { daemonField } from "../../../store";
import type { SurfaceEffects } from "./bridgeHost";

/** 手机上有对应页面的内置页名；`webhooks` 是设置里的一页。 */
export const builtinRoutes = (): string[] =>
  NAV_BUILTIN_TARGETS.filter((target) => target !== "webhooks" || untracked(() => settingsPage("webhooks")) !== undefined);

/** `target` 是内置页名或 `plugin:<identity>:<view>`；本端打不开的忽略。 */
export function openTarget(target: string): void {
  const view = parsePluginRouteId(target);
  if (view !== null) {
    const contributed = activityViews(untracked(() => daemonField("plugins")) ?? []).some(
      (ref) => ref.identity === view.identity && ref.view.id === view.viewId,
    );
    if (contributed) router.push({ name: "pluginView", identity: view.identity, view: view.viewId });
    else console.warn("plugin navigate ignored: target not available", target);
    return;
  }
  if (!builtinRoutes().includes(target)) {
    console.warn("plugin navigate ignored: target not available on this client", target);
    return;
  }
  if (target === "downloads") router.showDownloads();
  else if (target === "webhooks") router.push({ name: "settings", page: "webhooks" });
  else router.showFeeds();
}

/** 插件自己发过几条提示：命令的「已执行」不盖掉它们。 */
export let pluginToasts = 0;

export function showPluginToast(level: ToastLevel | string, text: string): void {
  pluginToasts += 1;
  const tone = level === "success" || level === "warning" || level === "error" ? level : "neutral";
  toast.show({ text, tone });
}

export const surfaceEffects = (onClose: (() => void) | null): SurfaceEffects => ({
  toast: showPluginToast,
  close: onClose,
  navigate: openTarget,
  openUrl: (url) => void openOutside(url),
  copy: (text) => {
    native.clipboard.write({ text }).catch((error: unknown) => toast.show({ tone: "error", text: reasonOf(error) }));
  },
});
