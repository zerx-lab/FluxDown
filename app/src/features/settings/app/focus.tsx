// 设置条目的定位：从搜索或别的页面打开时滚到那一项，高亮一次。
// `settings` 路由页给出要定位的条目；各页只把行（或整个 `Section`）包进 `SettingItem`，不用读 `focus`。
import type { JSX, ViewRef } from "nsh";
import { cleanup, context, createAnimatedValue, setAccessibilityFocus, untracked, View } from "nsh";
import { usePageState } from "../../../shell";

interface FocusTarget {
  id: string | undefined;
  /** 取走这次定位；窗口宽窄变化后页面重建，不再滚动和高亮。 */
  take: () => boolean;
}

const FocusContext = context<FocusTarget>({ id: undefined, take: () => false });

/** 先停留再退去，给人时间找到这一项；等间隔的四帧。 */
const GLOW = { frames: [1, 1, 1, 0], ms: 2200 };
/** 页面转场结束后再移动读屏焦点，否则会被系统移回页首。 */
const ANNOUNCE_MS = 600;

/** 只由 `settings` 路由页使用。 */
export function SettingsFocus(props: { focus?: string; children: JSX.Element }): JSX.Element {
  const pending = usePageState("settings-focus", () => true);
  const target: FocusTarget = {
    id: untracked(() => props.focus),
    take: () => {
      const first = untracked(pending);
      pending.set(false);
      return first;
    },
  };
  return <FocusContext.Provider value={target}>{props.children}</FocusContext.Provider>;
}

/** 要定位的是不是这些条目之一；收起的分组据此在打开时展开。 */
export function useFocusOn(...ids: readonly string[]): boolean {
  const { id } = FocusContext();
  return id !== undefined && ids.includes(id);
}

export interface SettingItemProps {
  /** 配置键或偏好键，与登记的 `SettingsKeyword.focus` 相同；一行管几个键时全部给出。 */
  id: string | readonly string[];
  children: JSX.Element;
}

export function SettingItem(props: SettingItemProps): JSX.Element {
  const target = FocusContext();
  const ids = untracked(() => props.id);
  const wanted = target.id !== undefined && (typeof ids === "string" ? ids === target.id : ids.includes(target.id));
  if (!wanted || !target.take()) return <View class="self-stretch">{props.children}</View>;

  let node: ViewRef | undefined;
  const glow = createAnimatedValue(1);
  const placing = setTimeout(() => {
    node?.reveal({ vertical: "center", animated: false });
    void glow.keyframes(GLOW.frames, { duration: GLOW.ms, easing: "easeOut" });
  }, 0);
  const announcing = setTimeout(() => {
    if (node !== undefined) setAccessibilityFocus(node);
  }, ANNOUNCE_MS);
  cleanup(() => {
    clearTimeout(placing);
    clearTimeout(announcing);
  });
  return (
    <View class="self-stretch" ref={node}>
      {props.children}
      <View
        class="absolute inset-0 rounded-control bg-primary/15"
        style={{ opacity: glow, pointerEvents: "none" }}
        accessibilityElementsHidden
        testID="setting-glow"
      />
    </View>
  );
}
