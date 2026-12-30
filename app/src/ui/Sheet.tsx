// 底部面板：标题、可滚动内容、固定操作区。iOS 用系统面板，见 `ios/Sheet.tsx`；其余平台在这里自绘。
// 自绘的一份：键盘避让、返回键与下滑关闭由系统层处理。
// 操作区在内容下面，手机横屏时在右侧一列。键盘弹出后放不下时，标题给正在输入的内容让位。
// 换排法只改样式，内容不重建，输入框不丢焦点。
import type { JSX } from "nsh";
import { effect, keyboardFrame, platform, safeArea, Scroll, type Signal, signal, View, windowSize } from "nsh";
import { Sheet as BaseSheet, type SheetDetent } from "nsh/base";
import { BarActions } from "./BarActions";
import { IconButton } from "./Button";
import { InSheet } from "./containers";
import { isCramped, isLandscape } from "./env";
import { SystemSheet } from "./ios/Sheet";
import { hairline } from "./marks";
import { slot } from "./slot";
import { uiStrings } from "./strings";
import { Text } from "./Text";
import type { BarAction } from "./types";

/** 用户以什么方式要求关闭：点背景、系统返回、下滑、面板上的按钮（含选中即关闭）。 */
export type SheetCloseReason = "backdrop" | "back" | "swipe" | "button";

export interface SheetProps {
  open: boolean;
  /** 用户要求关闭；外层把 `open` 改为 false 才真的关。 */
  onClose: (event: { reason: SheetCloseReason }) => void;
  /** 退场动画结束，可以卸载。 */
  onExited?: () => void;
  title: string;
  description?: string;
  /** `auto` 高度随内容（默认）；`half` 两段、每次从半屏起；`full` 两段、每次从全高起。打开后不变。 */
  size?: "auto" | "half" | "full";
  /** 固定操作区，放 `Button`；键盘弹出时停在键盘上方。手机横屏时是右侧窄列，并排的按钮要改成上下排（`isLandscape()`）。 */
  footer?: JSX.Element;
  /** 标题左侧，如返回上一步。 */
  leading?: BarAction;
  /** 标题右侧、关闭按钮之前，最多两个。 */
  trailing?: readonly BarAction[];
  /** 标题下、滚动内容之上固定的一行，如搜索框。 */
  pinned?: JSX.Element;
  /** 默认 true。内容自带 `List` 时传 false。 */
  scroll?: boolean;
  /** 默认 true：内容有页边距与 16 的间距。false 时贴边（整行可按的列表）。 */
  padded?: boolean;
  /** 默认 true。false 时没有关闭按钮，手势与返回也不关，出口只在 `footer`。 */
  dismissible?: boolean;
  /** 选中标题与内容，不含 `footer`；从打开到退场结束都在。 */
  testID?: string;
  children?: JSX.Element;
}

const REASONS: Partial<Record<string, SheetCloseReason>> = { backdropPress: "backdrop", cancel: "back", swipe: "swipe" };

const HANDLE = "mt-2 h-1 w-9 self-center rounded-full bg-border";

/** 面板的最大宽度，与 `max-w-160` 一致；更宽的窗口里居中。 */
const PANEL_WIDTH = 640;

const HALF: SheetDetent = { fraction: 0.5 };
const FULL: SheetDetent = "large";

const PlatformSheet = platform.os === "ios" ? SystemSheet : DrawnSheet;

const openSheets = signal(0);
/** 有面板开着，不论由谁打开。提示条在面板底下，要等它们关掉。 */
export const isSheetOpen = (): boolean => openSheets() > 0;

export function Sheet(props: SheetProps): JSX.Element {
  effect(() => {
    if (!props.open) return;
    openSheets.update((count) => count + 1);
    return () => openSheets.update((count) => count - 1);
  });
  return PlatformSheet(props);
}

function DrawnSheet(props: SheetProps): JSX.Element {
  const dismissible = () => props.dismissible !== false;
  /** 高度固定，不随内容。 */
  const fixed = () => props.size === "half" || props.size === "full";
  // 横屏的半屏只有一百多点高，只留全高一档。
  const resizable = () => fixed() && !isLandscape();
  const hasFooter = signal(false);
  // 用户拖到的那一档，null 是起始档。交给 `BaseSheet` 自己记的话，下次打开会停在上次的位置。
  const moved = signal<SheetDetent | null>(null);
  const detent = () => (resizable() ? (moved() ?? (props.size === "full" ? FULL : HALF)) : FULL);
  // 窗口比面板窄或差不多宽时，左右要让开刘海与挖孔。
  const gutter = () => Math.max(0, (windowSize().width - PANEL_WIDTH) / 2);
  return (
    <BaseSheet
      // 面板显示在最上层，原处只剩一个空节点；不脱离布局，它会在有 `gap` 的容器里多占一份间距。
      class="absolute"
      open={props.open}
      onOpenChange={({ open, reason }) => {
        if (!open) props.onClose({ reason: REASONS[reason] ?? "back" });
      }}
      onClose={() => {
        moved.set(null);
        props.onExited?.();
      }}
      closeOnBackdropPress={dismissible()}
      closeOnEscape={dismissible()}
      closeOnSwipe={dismissible()}
      detents={resizable() ? [HALF, FULL] : fixed() ? [FULL] : []}
      detent={detent()}
      onDetentChange={(event) => {
        if (resizable()) moved.set(event.detent);
      }}
      grabber={resizable() && !isCramped()}
      grabberClass={HANDLE}
      grabberAccessibilityLabel={uiStrings().resizeSheet}
      accessibilityLabel={props.title}
      accessibilityDescription={props.description}
      backdropClass="bg-scrim"
      popupClass={`mx-auto w-full max-w-160 rounded-t-container bg-raised shadow-float ${isLandscape() ? "flex-row" : ""}`}
      popupStyle={{
        maxHeight: fixed() ? undefined : "92%",
        paddingLeft: Math.max(0, safeArea().left - gutter()),
        paddingRight: Math.max(0, safeArea().right - gutter()),
      }}
      footerClass={hasFooter() && isLandscape() ? "mt-0 w-52 justify-end border-border" : ""}
      footerStyle={footerFrame()}
      footer={<SheetFooter sheet={props} shown={hasFooter} />}
    >
      <If when={!resizable() && dismissible() && !isCramped()}>
        <View class={isLandscape() ? "absolute left-0 right-0 top-0" : ""} style={{ pointerEvents: "none" }} accessibilityElementsHidden>
          <View class={HANDLE} />
        </View>
      </If>
      <SheetBody sheet={props} fixed={fixed()} hasFooter={hasFooter()} />
    </BaseSheet>
  );
}

/** 操作区外框：横屏时用发丝线与内容隔开；竖屏放不下时最多占键盘上方的一半，其余滚动。 */
function footerFrame() {
  if (isLandscape()) return { borderLeftWidth: hairline() };
  if (!isCramped()) return undefined;
  return { maxHeight: (windowSize().height - safeArea().top - keyboardFrame().height) / 2 };
}

function SheetBody(props: { sheet: SheetProps; fixed: boolean; hasFooter: boolean }): JSX.Element {
  const pinned = slot(() => props.sheet.pinned);
  const scrolls = () => props.sheet.scroll !== false;
  // 自带列表或有固定行时标题没有地方跟着滚，放不下就先收起。
  const headingScrolls = () => isCramped() && scrolls() && !pinned.filled();
  // 内容一直到面板底边时才由它避让安全区；操作区在下面时归操作区。
  const safeBottom = () => (props.hasFooter && !isLandscape() ? 0 : safeArea().bottom);
  // 系统层只把面板抬高「键盘减安全区」，末尾这一段仍在键盘后面。
  const covered = () => Math.min(keyboardFrame().height, safeBottom());
  const clear = () => safeBottom() - covered();
  const height = () => `min-h-0 ${props.fixed ? "flex-1" : "shrink"}`;
  return (
    // 放在这里而不是 `BaseSheet` 上：那个元素不显示，测试里永远选不到。
    <View
      class={`min-w-0 ${isLandscape() ? "flex-1" : height()} ${isCramped() && !headingScrolls() ? "pt-3" : ""}`}
      style={{ paddingBottom: covered() }}
      testID={props.sheet.testID}
    >
      <If when={!isCramped()}>
        <SheetHeading sheet={props.sheet} bounded />
      </If>
      <If when={pinned.filled()}>
        <View class="px-4 pb-3">{pinned.view()}</View>
      </If>
      <If
        when={scrolls()}
        else={
          // 列表自己避让安全区；操作区在侧边时它不知道，这里代劳。
          <View class={height()} style={{ paddingBottom: props.hasFooter ? clear() : 0 }}>
            <InSheet.Provider value={false}>{props.sheet.children}</InSheet.Provider>
          </View>
        }
      >
        <Scroll class={height()} keyboardDismissMode="interactive" keyboardShouldPersistTaps="handled">
          <If when={headingScrolls()}>
            <SheetHeading sheet={props.sheet} />
          </If>
          <View class={props.sheet.padded === false ? "" : "gap-4 px-4"} style={{ paddingBottom: 16 + clear() }}>
            <InSheet.Provider value={props.sheet.padded !== false}>{props.sheet.children}</InSheet.Provider>
          </View>
        </Scroll>
      </If>
    </View>
  );
}

/**
 * 标题常带文件名、主机名，大字号下能比面板还高。`bounded` 时文字最多占一半高度，
 * 超出的在原处滚动，内容与关闭按钮始终看得见；跟着内容滚动时不用限制。
 */
function SheetHeading(props: { sheet: SheetProps; bounded?: boolean }): JSX.Element {
  const height = signal(0);
  const limit = () => (props.bounded ? (windowSize().height - safeArea().top) / 2 : undefined);
  return (
    <View class="flex-row items-start gap-1 pb-2 pl-4 pr-1 pt-1">
      <If when={props.sheet.leading}>{(action) => <BarActions items={[action()]} />}</If>
      <Scroll class="min-w-0 flex-1" style={{ maxHeight: limit() }} scrollable={height() > (limit() ?? Number.POSITIVE_INFINITY)}>
        <View class="gap-1 py-3" onLayout={({ bounds }) => height.set(bounds.size.height)}>
          <Text variant="heading">{props.sheet.title}</Text>
          <If when={props.sheet.description}>
            {(description) => (
              <Text variant="meta" tone="muted">
                {description()}
              </Text>
            )}
          </If>
        </View>
      </Scroll>
      <BarActions items={props.sheet.trailing} />
      <If when={props.sheet.dismissible !== false}>
        <IconButton icon="x" tone="muted" label={uiStrings().close} onPress={() => props.sheet.onClose({ reason: "button" })} />
      </If>
    </View>
  );
}

/** 每次打开新建一份；有没有内容告诉正文，由谁避让安全区只算一次。 */
function SheetFooter(props: { sheet: SheetProps; shown: Signal<boolean> }): JSX.Element {
  const footer = slot(() => props.sheet.footer);
  effect(() => props.shown.set(footer.filled()));
  return (
    <If when={footer.filled()}>
      <Scroll class="min-h-0 shrink" scrollable={isLandscape() || isCramped()} keyboardShouldPersistTaps="handled">
        <View
          class="gap-2 border-border bg-raised px-4 pt-3"
          style={{ borderTopWidth: isLandscape() ? 0 : hairline(), paddingBottom: safeArea().bottom + 12 }}
        >
          {footer.view()}
        </View>
      </Scroll>
    </If>
  );
}
