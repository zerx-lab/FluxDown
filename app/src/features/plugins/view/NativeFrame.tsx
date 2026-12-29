// 外壳的插件组件加上它的通道：启动参数、主题与语言事件、组件发来的调用。
import type { JSX } from "nsh";
import { effect, type NativeComponentRef, untracked } from "nsh";
import { language } from "../../../i18n";
import type { BridgeHost, PluginParams, PortableFrame } from "../../../shared/pluginView";
import { usePageActive } from "../../../shell";
import { dispatch } from "./bridgeHost";
import { command, PluginView } from "./component";
import { readTheme, stampTheme } from "./theme";

export interface NativeFrameProps {
  app: string;
  scope: string;
  capabilities: string;
  params: Omit<PluginParams, "theme" | "locale" | "portable">;
  bridge: BridgeHost;
  /** 仅可移植视图：当前画面。 */
  frame?: () => PortableFrame;
  onError: (message: string) => void;
}

/** 首次的值已在启动参数里；之后每次变化发一次。 */
function follow<T>(read: () => T, send: (value: T) => void): void {
  let first = true;
  effect(() => {
    const value = read();
    if (first) {
      first = false;
      return;
    }
    untracked(() => send(value));
  });
}

export function NativeFrame(props: NativeFrameProps): JSX.Element {
  let view: NativeComponentRef | undefined;
  const active = usePageActive();
  const send = (name: string, data: unknown): void => command(view, "send", { name, data });
  // 启动参数只在载入时读取，组件存续期间不变。
  const params = untracked(() =>
    JSON.stringify({ ...props.params, theme: stampTheme(readTheme()), locale: language(), portable: props.frame?.() }),
  );
  follow(readTheme, (theme) => send("fluxdown.theme", stampTheme(theme)));
  follow(language, (locale) => send("fluxdown.locale", locale));
  const frame = untracked(() => props.frame);
  if (frame !== undefined) follow(frame, (value) => send("portable.frame", value));
  return (
    <PluginView
      ref={(node) => (view = node)}
      testID="plugin-view"
      class="flex-1 self-stretch"
      app={props.app}
      scope={props.scope}
      capabilities={props.capabilities}
      params={params}
      active={active()}
      onCall={(call) => dispatch(props.bridge, call, (reply) => command(view, "reply", reply))}
      onError={({ message }) => props.onError(message)}
    />
  );
}
