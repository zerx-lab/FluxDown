// 平板双栏。窄屏的推入页由外层决定。Android 的页面不管右边的安全区，由这里避让；iOS 每一栏是自己的导航栈，各自避让。
import type { JSX } from "nsh";
import { platform, safeArea, View } from "nsh";
import { hairline } from "./marks";
import { slot } from "./slot";

export interface SplitPaneProps {
  /** 左栏，宽 360–420；里面的 `Page` 没有放在导航栈里时传 `embedded`。 */
  list: JSX.Element;
  /** 右栏；没有选中项时给 undefined。 */
  detail?: JSX.Element;
  /** 右栏没有内容时显示。 */
  placeholder?: JSX.Element;
}

export function SplitPane(props: SplitPaneProps): JSX.Element {
  const detail = slot(() => props.detail);
  return (
    <View class="flex-1 flex-row bg-background" style={{ paddingRight: platform.os === "ios" ? 0 : safeArea().right }}>
      <View class="w-[40%] min-w-90 max-w-105 shrink-0">{props.list}</View>
      <View class="bg-border" style={{ width: hairline() }} />
      <View class="min-w-0 flex-1">
        <If when={detail.filled()} else={<View class="flex-1 justify-center">{props.placeholder}</View>}>
          {detail.view()}
        </If>
      </View>
    </View>
  );
}
