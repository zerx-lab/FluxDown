// 应用根：加载插件根视图，画视图与浮层。
import { computed, effect, signal, Text, View, type ViewStyle } from "nsh";
import { applyTheme } from "../ui";
import { prefetchClipboard } from "./clipboard";
import { Overlays } from "./render/overlays";
import { textStyle } from "./render/text";
import { ViewRoot } from "./render/view_root";
import { report } from "./scope";
import { setRemSize, type Style } from "./style";
import { bodySize, colors, theme, uiSnapshot } from "./theme";
import { View as GpuiView, ViewEntity, type ViewClass } from "./view";

export function App(props: { load: () => Promise<unknown> }) {
  const entity = signal<ViewEntity | null>(null);
  const failure = signal<string | null>(null);
  effect(() => applyTheme(uiSnapshot()));
  // gpui-component 的 `Root` 把主题字号写成窗口 rem。
  effect(() => setRemSize(bodySize()));
  prefetchClipboard();

  const start = async () => {
    const Class = await props.load();
    if (typeof Class !== "function" || !(Class.prototype instanceof GpuiView))
      throw new TypeError("the plugin's view module must default-export a View subclass");
    entity.set(ViewEntity.construct(Class as ViewClass, {}));
  };
  start().catch((error: unknown) => {
    report("plugin view", error);
    failure.set(error instanceof Error ? error.message : String(error));
  });

  // 行高不在根上写死：gpui 默认随字号缩放（见 `textStyle`）。
  const ink = computed((): Style => {
    const { sans } = theme().typography as { sans: string };
    return {
      color: colors().foreground,
      fontSize: bodySize(),
      ...(sans !== "system-ui" && !sans.startsWith(".") ? { fontFamily: sans } : null),
    };
  });
  // 根不画底色：同桌面端嵌入的脚本视图，露出宿主页面或弹窗的底色。
  return (
    <View style={{ flexDirection: "column", width: "100%", height: "100%" }}>
      <If when={failure()}>
        {(message) => <Text style={textStyle({ ...ink(), color: colors().destructive }) as ViewStyle}>{message()}</Text>}
      </If>
      <Each of={entity() ? [entity()!] : []}>{(current: () => ViewEntity) => <ViewRoot entity={current()} ink={ink} fill />}</Each>
      <Overlays ink={ink} />
    </View>
  );
}
