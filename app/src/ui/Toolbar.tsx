// 多选时的操作条，放进 `Page` 的 `footer`。
import type { JSX } from "nsh";
import { platform, View } from "nsh";
import { FloatingActions } from "./Button";
import { Text } from "./Text";

export interface ToolbarProps {
  /** 写在按钮上方的说明，如某个动作此刻为什么不可用。 */
  notes?: readonly string[];
  /** `IconButton`，以及由它打开的菜单；最多五个。 */
  children: JSX.Element;
  testID?: string;
}

/** iOS 的操作区没有底，工具条自己是一块玻璃，只有一排按钮时正好是胶囊；Android 的底由 `Page` 的操作区给。 */
const LOOK =
  platform.os === "ios"
    ? { bar: "rounded-[28px] px-2 py-1", notes: "px-4 pt-2", style: { glassEffect: "regular" } as const }
    : { bar: "", notes: "", style: undefined };

export function Toolbar(props: ToolbarProps): JSX.Element {
  return (
    <FloatingActions.Provider value={false}>
      <View class={`gap-1 ${LOOK.bar}`} style={LOOK.style} testID={props.testID}>
        <If when={(props.notes?.length ?? 0) > 0}>
          <View class={`gap-1 ${LOOK.notes}`}>
            <Each of={props.notes ?? []} key={(note) => note}>
              {(note) => (
                <Text variant="meta" tone="muted" align="center">
                  {note()}
                </Text>
              )}
            </Each>
          </View>
        </If>
        <View class="min-h-12 flex-row items-center justify-around">{props.children}</View>
      </View>
    </FloatingActions.Provider>
  );
}
