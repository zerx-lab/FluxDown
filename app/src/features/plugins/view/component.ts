// 外壳注册的插件界面组件（CONTRACT §3.13）：一个组件是一个独立的 NSH 应用。
import { type NativeComponentRef, nativeComponent } from "nsh";

export interface PluginViewProps {
  /** `"portable"` = 随包的可移植视图渲染器；其余是 `plugins.stage` 的 key。 */
  app: string;
  /** 数据归属 `<hostId>/<identity>`。 */
  scope: string;
  /** NSH 能力授权，JSON 文本。 */
  capabilities: string;
  /** `PluginParams`，JSON 文本；只在载入时读取。 */
  params: string;
  /** 在最上面那一页：Android 只让这样的界面接系统返回。iOS 的返回手势本来就落在看得见的界面上，不理会它。 */
  active: boolean;
}

export interface PluginViewEvents {
  /** 应用的 `host.call` / `host.post`。 */
  call: { id: string; name: string; data: unknown };
  /** 起不来或已停止，不会再有画面。 */
  error: { message: string };
}

export const PluginView = nativeComponent<PluginViewProps, PluginViewEvents>("fluxdown.plugin", {
  props: ["app", "scope", "capabilities", "params", "active"],
  events: ["call", "error"],
});

/** 组件命令与参数。 */
export interface PluginViewCommands {
  reply: { id: string; value?: unknown; error?: string };
  send: { name: string; data: unknown };
}

export function command<K extends keyof PluginViewCommands>(
  view: NativeComponentRef | undefined,
  name: K,
  args: PluginViewCommands[K],
): void {
  view?.command(name, args);
}
