// 可移植视图应用：接收宿主帧与主题，渲染整棵树。
import { cleanup, computed, Scroll, View } from "nsh";
import { Alert, applyTheme, theme } from "../ui";
import { touch } from "../ui/responsive";
import type { PortableBridge } from "./bridge";
import { Portable, type PortableContext } from "./context";
import { NodeView } from "./node";
import { bool, str } from "./props";
import { PortableSession } from "./session";

const LABELS = {
  zh: { input: "输入框", select: "选择", progress: "进度", loading: "加载中", tabs: "标签页", table: "表格", list: "列表" },
  en: { input: "Text field", select: "Select", progress: "Progress", loading: "Loading", tabs: "Tabs", table: "Table", list: "List" },
};

export function PortableApp(props: { bridge: PortableBridge }) {
  const bridge = props.bridge;
  const params = bridge.params;
  applyTheme(params.theme);
  const session = new PortableSession(bridge, params.portable);
  let locale = params.locale;
  cleanup(bridge.on("fluxdown.theme", applyTheme));
  cleanup(bridge.on("fluxdown.locale", (next) => (locale = next)));
  cleanup(bridge.on("portable.frame", (frame) => session.accept(frame)));
  cleanup(() => session.dispose());

  const tree = computed(() => session.frame()?.tree ?? null);
  // 与 `host.rs::render_open` 一致：根是可增长的纵向 stack 时占满高度。
  const fill = computed(() => {
    const root = tree();
    return root !== null && root.k === "stack" && str(root.p, "direction") !== "row" && bool(root, "grow");
  });
  const context: PortableContext = {
    session,
    bridge,
    fill,
    label: (key) => LABELS[locale?.startsWith("zh") ? "zh" : "en"][key],
  };
  return (
    <Portable.Provider value={context}>
      <View style={{ flexGrow: 1, alignSelf: "stretch" }}>
        <Scroll
          testID="portable-root"
          style={{ flexGrow: 1, flexShrink: 1, flexBasis: 0, minHeight: 0 }}
          contentStyle={{
            gap: theme().space.sm,
            ...(fill() ? { height: "100%" } : {}),
            // 页面延伸到屏幕底部时，最后一行不压在系统手势条下。
            ...(touch() ? { paddingBottom: "env(safe-area-inset-bottom)" } : {}),
          }}
          // 软键盘弹出时点按钮直接生效；被键盘挡住的输入框由系统滚进可视区。
          keyboardShouldPersistTaps="handled"
        >
          <If when={session.banner()}>
            {(message) => <Alert testID="portable-banner" tone="danger" text={message()} />}
          </If>
          <View style={fill() ? { flexGrow: 1, flexShrink: 1, flexBasis: 0, minHeight: 0 } : {}}>
            <Each of={tree() ? [tree()!] : []} key={(node) => `${node.id}\u0000${node.k}`}>
              {(node) => <NodeView node={node} />}
            </Each>
          </View>
        </Scroll>
      </View>
    </Portable.Provider>
  );
}
