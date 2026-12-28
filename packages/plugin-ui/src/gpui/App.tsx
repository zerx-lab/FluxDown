// 应用根：加载插件根视图，画视图与浮层。
import { computed, effect, host, signal, Text, View, type ViewStyle } from "nsh";
import { applyTheme } from "../ui";
import { prefetchClipboard } from "./clipboard";
import { phone } from "./phone";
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
  // 手机宿主按电脑窗口给宽度并可横向滚动。内容压缩到最小仍放不下时报出需要的宽度，由宿主加宽，否则右侧的控件够不到。
  // 只增不减：加宽后内容重新排版，跟着缩小会来回跳。
  const given = signal(0);
  const needed = signal(0);
  let reported = 0;
  effect(() => {
    const width = Math.ceil(needed());
    if (given() === 0 || width <= Math.max(given(), reported) + 1) return;
    reported = width;
    host.post("fluxdown.contentWidth", { width });
  });
  // 根不画底色：同桌面端嵌入的脚本视图，露出宿主页面或弹窗的底色。
  return (
    <View
      style={{ flexDirection: "column", width: "100%", height: "100%" }}
      onLayout={
        phone
          ? ({ bounds }) => {
              // 外层先于内层报告：转屏变窄时，内层的旧宽度不能拿来和新的可用宽度比。
              needed.set(0);
              given.set(bounds.size.width);
            }
          : undefined
      }
    >
      <If when={failure()}>
        {(message) => <Text style={textStyle({ ...ink(), color: colors().destructive }) as ViewStyle}>{message()}</Text>}
      </If>
      <Each of={entity() ? [entity()!] : []}>
        {(current: () => ViewEntity) =>
          phone ? (
            <View
              style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minHeight: 0, alignSelf: "flex-start", width: "min-content", minWidth: "100%" }}
              onLayout={({ bounds }) => needed.set(bounds.size.width)}
            >
              <ViewRoot entity={current()} ink={ink} fill />
            </View>
          ) : (
            <ViewRoot entity={current()} ink={ink} fill />
          )
        }
      </Each>
      <Overlays ink={ink} />
    </View>
  );
}
