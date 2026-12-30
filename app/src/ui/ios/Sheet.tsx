// iOS 的面板：系统 page sheet，标题与按钮在它自己的系统标题栏里。
// 内容从标题栏和操作区下面滚过，边缘由系统渐隐；换档、下滑关闭与键盘避让也都是系统的。
import type { JSX, ScrollRef, Signal } from "nsh";
import { cleanup, computed, context, effect, safeArea, safeAreaInsets, Scroll, signal, untracked, View, windowSize } from "nsh";
import { createNavStack, Dialog, NavPage, NavStack, type SheetDetent } from "nsh/base";
import { BarActions } from "../BarActions";
import { FloatingActions } from "../Button";
import { InSheet } from "../containers";
import { isCramped, isLandscape } from "../env";
import type { SheetCloseReason, SheetProps } from "../Sheet";
import { SheetAsks } from "../SheetAsks";
import { slot } from "../slot";
import { uiStrings } from "../strings";
import { Text } from "../Text";
import type { BarAction } from "../types";
import { useHeaderItems } from "./headerItems";
import { aboveKeyboard, typedKeyboard } from "./menusKeyboard";

/** 系统收起面板要半秒左右。还没显示出来就关掉的面板，系统不报告它消失，等这么久就当作已经收起。 */
const LEAVE_TIMEOUT_MS = 1000;

/** 面板已经滑走，外层过这么久还没关，就放回来。 */
const PUT_BACK_MS = 300;

/** 标题栏高度。系统在面板开始升起之后才报告，之前按上一次的排，内容不会跳一下。 */
let barHeight = 70;

/** 内容末尾与操作区、操作区与屏幕底边的最小间距。 */
const GAP = 16;

/** 平板上居中卡片的宽度，由系统定；手机横屏时面板占满宽度。 */
const CARD_WIDTH = 540;

/** 面板开着时告诉它下面那层：盖上来（1）或离开（-1）。 */
const SheetCover = context<((by: 1 | -1) => void) | null>(null);

export function SystemSheet(props: SheetProps): JSX.Element {
  // 每次打开新建一份内容。关闭时先从界面树取下、不释放，系统收起面板时内容还在；收完才释放。
  const made = signal(0);
  const shown = signal(false);
  let count = 0;
  let leaving: number | undefined;
  /** 系统已经收起面板，外层还没关；系统不会再报告一次。 */
  let left = false;
  const stopWaiting = () => {
    clearTimeout(leaving);
    leaving = undefined;
  };
  const gone = () => {
    if (leaving === undefined) return;
    stopWaiting();
    made.set(0);
    props.onExited?.();
  };
  effect(() => {
    const { open } = props;
    untracked(() => {
      if (open === shown()) return;
      stopWaiting();
      if (open) {
        count += 1;
        left = false;
        made.set(count);
      } else {
        leaving = setTimeout(gone, left ? 0 : LEAVE_TIMEOUT_MS);
      }
      shown.set(open);
    });
  });
  cleanup(stopWaiting);
  const cover = SheetCover();
  effect(() => {
    if (!shown()) return;
    cover?.(1);
    cleanup(() => cover?.(-1));
  });
  const layer = computed<JSX.Element>(() => {
    const id = made();
    if (id === 0) return null;
    return (
      <SheetLayer
        sheet={props}
        onLeft={(away) => {
          left = away;
        }}
        onGone={() => {
          if (made() === id) gone();
        }}
      />
    );
  });
  return <>{shown() ? layer() : null}</>;
}

/** `onLeft`：系统收起了面板而外层还开着，放回来时给 false。`onGone`：外层关闭后，面板已经收完。 */
function SheetLayer(props: { sheet: SheetProps; onLeft: (away: boolean) => void; onGone: () => void }): JSX.Element {
  const asks = SheetAsks();
  const size = untracked(() => props.sheet.size ?? "auto");
  const pages = createNavStack([{ name: "sheet" }]);
  const height = signal<number | null>(null);
  const present = signal(true);
  const covers = signal(0);
  const dismissible = () => props.sheet.dismissible !== false;
  const detents = (): SheetDetent[] => {
    if (size !== "auto") return ["medium", "large"];
    const value = height();
    return value === null ? [] : [{ height: value }];
  };
  // 系统按这两个值当场决定能不能收起。关不掉时面板弹回原位，只报告用户试过。
  const swipes = () => dismissible() && !asks();
  const escapes = () => swipes() && props.sheet.leading === undefined;
  const close = (reason: SheetCloseReason) => {
    if (untracked(dismissible)) props.sheet.onClose({ reason });
  };
  let attempted = false;
  let putBack: number | undefined;
  cleanup(() => clearTimeout(putBack));

  const closeAction = (): BarAction => ({ id: "close", icon: "x", label: uiStrings().close, onPress: () => close("button") });
  /** 面板里的上一步与系统的返回键同一个箭头。 */
  const leading = (): BarAction[] => {
    const action = props.sheet.leading;
    return action === undefined ? [] : [action.icon === "arrow-left" ? { ...action, icon: "chevron-left" } : action];
  };
  const leadingItems = useHeaderItems(leading, "left");
  const trailingItems = useHeaderItems(() => props.sheet.trailing, "right");
  const closeItem = computed(() =>
    dismissible() ? [{ key: "close", systemItem: "close", label: uiStrings().close, sharesBackground: false, onPress: () => close("button") } as const] : [],
  );
  const hasLeading = () => props.sheet.leading !== undefined;
  const leftItems = computed(() => (hasLeading() ? leadingItems() : closeItem()));
  const rightItems = computed(() => (hasLeading() ? [...closeItem(), ...trailingItems()] : trailingItems()));
  // 真机的标题栏只用上面的数据；这两组视图不显示，界面测试靠它们按到按钮。
  const leftActions = () => (hasLeading() ? leading() : dismissible() ? [closeAction()] : []);
  const rightActions = () => [...(props.sheet.trailing ?? []), ...(hasLeading() && dismissible() ? [closeAction()] : [])];

  return (
    // 系统面板不占原处的位置；外面这层在关闭时整个取下。
    <View class="absolute">
      <Dialog
        open={present()}
        // 宽屏是居中的卡片；窄屏由系统排成与 `pageSheet` 一样。
        presentation="formSheet"
        class="flex-1"
        detents={detents()}
        defaultDetent={size === "half" ? "medium" : size === "full" ? "large" : undefined}
        grabber={size !== "auto"}
        closeOnSwipe={swipes()}
        closeOnEscape={escapes()}
        accessibilityLabel={props.sheet.title}
        onCancel={() => {
          // 能收起时紧接着就是 `onOpenChange`；没有来，说明面板还在，由外层决定。
          attempted = true;
          queueMicrotask(() => {
            if (!attempted) return;
            attempted = false;
            close(untracked(swipes) ? "back" : "swipe");
          });
        }}
        onOpenChange={({ reason }) => {
          attempted = false;
          close(reason === "swipe" ? "swipe" : "back");
        }}
        onClose={() => {
          if (!untracked(() => props.sheet.open)) {
            props.onGone();
            return;
          }
          // 面板已经收起，外层还开着：可能在等主机答复，马上会关；到时还没关就放回来，内容原样。
          props.onLeft(true);
          putBack = setTimeout(() => {
            if (!untracked(() => props.sheet.open)) return;
            props.onLeft(false);
            present.set(false);
            queueMicrotask(() => present.set(true));
          }, PUT_BACK_MS);
        }}
      >
        <NavStack state={pages} class="flex-1">
          {() => (
            <NavPage
              title={props.sheet.title}
              headerTransparent
              headerShadowVisible={false}
              headerLeft={<BarActions items={leftActions()} />}
              headerRight={<BarActions items={rightActions()} />}
              ios={{ headerLeftItems: leftItems(), headerRightItems: rightItems() }}
            >
              <SheetAsks.Provider value={() => false}>
                <SheetCover.Provider value={(by) => covers.update((count) => count + by)}>
                  <SheetBody sheet={props.sheet} covered={covers() > 0} onHeight={(value) => height.set(value)} />
                </SheetCover.Provider>
              </SheetAsks.Provider>
            </NavPage>
          )}
        </NavStack>
      </Dialog>
    </View>
  );
}

function SheetBody(props: { sheet: SheetProps; covered: boolean; onHeight: (height: number) => void }): JSX.Element {
  const reported = safeAreaInsets();
  /** 面板四周要让开的宽度；上边是标题栏。 */
  const insets = computed(() => {
    const now = reported();
    if (now.top === 0) return { ...safeArea(), top: barHeight };
    barHeight = now.top;
    return now;
  });
  const scroller = signal<ScrollRef | null>(null);
  const pinned = slot(() => props.sheet.pinned);
  const pinnedHeight = signal(0);
  const contentHeight = signal(0);
  const actionsHeight = signal(0);
  const scrolls = () => props.sheet.scroll !== false;
  const typing = () => typedKeyboard() > 0;
  const top = () => insets().top + (pinned.filled() ? pinnedHeight() : 0);
  /** 操作区离底边的距离；键盘弹出时是离键盘的距离。 */
  const rest = () => (typing() ? 12 : Math.max(insets().bottom, GAP));
  /** 操作区盖在内容上的高度，不含键盘；横屏时它在旁边，不盖住内容。 */
  const covered = () => (actionsHeight() > 0 && !isLandscape() ? actionsHeight() + rest() : 0);
  const below = () => covered() || (typing() ? 0 : insets().bottom) + GAP;
  // 系统会在这个高度之外自己加上底部安全区。
  effect(() => {
    if (contentHeight() === 0) return;
    const { bottom } = insets();
    const actions = actionsHeight() > 0 ? actionsHeight() + Math.max(bottom, GAP) - bottom : GAP;
    props.onHeight(Math.ceil(top() + contentHeight() + actions));
  });
  return (
    // 深色的半屏玻璃会透出后面的内容，次要文字的对比度只剩约 2:1；垫上这层后在 4.5:1 以上。
    <View class="flex-1 flex-row dark:bg-raised/95" style={{ paddingLeft: insets().left, paddingRight: insets().right }}>
      <View class="min-w-0 flex-1" testID={props.sheet.testID}>
        <If
          when={scrolls()}
          else={
            <View class="min-h-0 flex-1" style={{ paddingTop: top() }}>
              <Lead sheet={props.sheet} class="px-4 pb-3" />
              <View class="min-h-0 flex-1" style={{ paddingBottom: aboveKeyboard(covered()) }}>
                <InSheet.Provider value={false}>{props.sheet.children}</InSheet.Provider>
              </View>
            </View>
          }
        >
          <Scroll
            ref={(node: ScrollRef) => scroller.set(node)}
            class="flex-1"
            contentInset={{ top: top(), bottom: below() }}
            scrollbarInset={{ top: top(), bottom: covered() }}
            keyboardDismissMode="interactive"
            keyboardShouldPersistTaps="handled"
          >
            <View onLayout={({ bounds }) => contentHeight.set(bounds.size.height)}>
              <Lead sheet={props.sheet} class="px-4 pb-4" />
              <View class={props.sheet.padded === false ? "" : "gap-4 px-4"}>
                <InSheet.Provider value={props.sheet.padded !== false}>{props.sheet.children}</InSheet.Provider>
              </View>
            </View>
          </Scroll>
        </If>
        <View
          class="absolute left-0 right-0 top-0"
          style={{ paddingTop: insets().top, pointerEvents: "box-none" }}
          ios={{ scrollEdgeElement: edge(scroller(), "top") }}
        >
          <If when={pinned.filled()}>
            <View class="px-4 pb-3" onLayout={({ bounds }) => pinnedHeight.set(bounds.size.height)}>
              {pinned.view()}
            </View>
          </If>
        </View>
      </View>
      <FloatingActions.Provider value={true}>
        <SheetActions
          sheet={props.sheet}
          covered={props.covered}
          scroller={scroller()}
          height={actionsHeight}
          top={insets().top}
          rest={rest()}
        />
      </FloatingActions.Provider>
    </View>
  );
}

const edge = (scrollView: ScrollRef | null, side: "top" | "bottom") => (scrollView === null ? undefined : { scrollView, edge: side });

/** 操作区：浮在内容末尾之上，跟着键盘走；手机横屏时是右侧一列。放不下时自己滚动。 */
function SheetActions(props: {
  sheet: SheetProps;
  /** 上面又开了一层面板。 */
  covered: boolean;
  scroller: ScrollRef | null;
  height: Signal<number>;
  top: number;
  rest: number;
}): JSX.Element {
  const footer = slot(() => props.sheet.footer);
  /** 没被盖住时排在哪里；横屏时在右侧一列，不记。 */
  let place = 0;
  // 系统会把被盖住的面板缩到与上面那层一样高，内容当场按新高度排版，底部对齐的按钮会先跳到内容上面。
  const held = () => props.covered && !isLandscape() && place > 0;
  effect(() => {
    if (!footer.filled()) props.height.set(0);
  });
  const tight = () => isLandscape() || isCramped();
  const limit = () => {
    if (!isCramped() || isLandscape()) return undefined;
    return (windowSize().height - safeArea().top - typedKeyboard() - props.top) / 2;
  };
  const Content = () => (
    <View class="gap-2 px-4 pt-3" onLayout={({ bounds }) => props.height.set(bounds.size.height)}>
      {footer.view()}
    </View>
  );
  return (
    <If when={footer.filled()}>
      <View
        class={isLandscape() ? "w-52 justify-end" : "absolute bottom-0 left-0 right-0"}
        style={{
          top: held() ? place : undefined,
          bottom: held() ? "auto" : undefined,
          paddingTop: isLandscape() ? props.top : 0,
          paddingBottom: aboveKeyboard(props.rest),
          pointerEvents: "box-none",
        }}
        onLayout={({ bounds }) => {
          if (!props.covered && !isLandscape()) place = bounds.origin.y;
        }}
        ios={{ scrollEdgeElement: isLandscape() ? undefined : edge(props.scroller, "bottom") }}
      >
        <If when={tight()} else={<Content />}>
          <Scroll class="min-h-0 shrink" style={{ maxHeight: limit() }} keyboardShouldPersistTaps="handled">
            <Content />
          </Scroll>
        </If>
      </View>
    </If>
  );
}

/** 内容的第一段：标题栏里放不下的标题写出全文，接着是说明。 */
function Lead(props: { sheet: SheetProps; class: string }): JSX.Element {
  const buttons = () => {
    const { leading, trailing, dismissible } = props.sheet;
    const close = dismissible === false ? 0 : 1;
    const sides = leading === undefined ? [close, trailing?.length ?? 0] : [1, (trailing?.length ?? 0) + close];
    return sides.reduce((width, count) => width + (count === 0 ? 16 : 28 + 44 * count), 0);
  };
  const width = () => (isLandscape() ? windowSize().width : Math.min(windowSize().width, CARD_WIDTH));
  const cut = () => barTextWidth(props.sheet.title) > width() - buttons();
  return (
    <If when={cut() || props.sheet.description}>
      <View class={`gap-1 ${props.class}`}>
        <If when={cut()}>
          <Text variant="heading">{props.sheet.title}</Text>
        </If>
        <If when={props.sheet.description}>
          {(description) => (
            <Text variant="meta" tone="muted">
              {description()}
            </Text>
          )}
        </If>
      </View>
    </If>
  );
}

/** 标题栏字号（17 pt 半粗，不随系统字号变）下的大致宽度，宁可估宽：多写一遍全文好过看不到。 */
function barTextWidth(text: string): number {
  let width = 0;
  for (const char of text) {
    if (char > "\u2e7f") width += 17.5;
    else if (/[\sfijlrtI1.,:;'"|!()[\]/\\-]/.test(char)) width += 6.5;
    else if (/[A-Zmw@%&_]/.test(char)) width += 13;
    else width += 10.5;
  }
  return width;
}
