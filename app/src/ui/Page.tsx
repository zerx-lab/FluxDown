// 页面外壳。根页：大标题随内容滚走，标题栏随后显出紧凑标题；二级页：返回按钮加标题；`bare`：没有标题栏。
// 默认整页滚动，长列表放在里面用 `<List viewport="parent">`；要用自带滚动的 `List` 时传 `scroll={false}`。
// iOS 用系统标题栏，见 `ios/Page.tsx`；这里是 Android 自绘的一套。
import type { JSX, ScrollRef, Signal } from "nsh";
import { cleanup, computed, createAnimatedValue, effect, platform, safeArea, Scroll, signal, View } from "nsh";
import { NavPage } from "nsh/base";
import { BackHandler } from "nsh/mobile";
import { settle } from "../theme/motion";
import { BarActions } from "./BarActions";
import { Button, FloatingActions, IconButton } from "./Button";
import { FooterNotes } from "./FooterNote";
import { bottomSafeArea, DOCK_HEIGHT, DOCK_MARGIN, dockInset, dockOffset, hasRail, isCramped, keyboardHeight, keyboardPadding } from "./env";
import { GlassBed } from "./glass";
import { SystemPage } from "./ios/Page";
import { hairline } from "./marks";
import { PAGE_COLUMN, PAGE_MARGIN, PageHostContext, type PageProps, type PageSelection } from "./pageHost";
import { coveredBy, createScroller, followTop, PageFrameContext, SCROLL_REPORT_MS } from "./pageScroll";
import { slot } from "./slot";
import { createYielding } from "./revealTyping";
import { uiStrings } from "./strings";
import { Text } from "./Text";

/** 标题栏高度；栏内文字限制了放大倍数，不会被裁。 */
const BAR = 56;

export const Page: (props: PageProps) => JSX.Element = platform.os === "ios" ? SystemPage : DrawnPage;

function DrawnPage(props: PageProps): JSX.Element {
  const host = PageHostContext();
  // 导航页每次返回都会通知，放行的也一样。
  const onBackPress = () => {
    if (props.popOnBack === false) props.onBackPress?.();
    else if (host?.held()) host.onBack?.();
  };
  return (
    <If when={!(props.embedded ?? host?.embedded)} else={<PageBody page={props} />}>
      <NavPage
        title={props.title}
        headerVisible={false}
        animation={host?.instant() ? "none" : "default"}
        popOnBack={props.popOnBack !== false && !host?.held()}
        onBackPress={onBackPress}
      >
        <PageBody page={props} />
      </NavPage>
    </If>
  );
}

function PageBody(props: { page: PageProps }): JSX.Element {
  const host = PageHostContext();
  const hasBack = () => props.page.onBack !== undefined || host?.backButton === true;
  const leave = () => {
    if (props.page.popOnBack === false) props.page.onBackPress?.();
    else if (props.page.onBack) props.page.onBack();
    else host?.onBack?.();
  };
  // 双栏里没有导航栈替它接系统返回。不该接时不登记：有登记时系统不预览返回手势。
  if (host?.embedded && host.onBack) {
    effect(() => {
      if (!host.takesBack()) return;
      BackHandler.on("press", () => {
        leave();
        return true;
      });
    });
  }
  effect(() => host?.onSelecting(Boolean(props.page.selection)));

  const scroller = createScroller(host?.scroll);
  followTop(
    scroller,
    () => host?.toTop() ?? 0,
    () => props.page.contentKey,
  );

  // 正在这一页里输入；面板里的输入不算。换到另一个输入框时会先失去焦点，等键盘收起才算输完，免得标题栏来回跳。
  const focused = signal(false);
  const typing = computed<boolean>((was = false) => focused() || (was && keyboardHeight() > 0));
  // 矮窗口里给输入框让位：标题栏随内容滚动，底部操作区先收起。
  const cramped = () => typing() && isCramped();
  const yielding = createYielding(typing);
  const footerHidden = () => cramped() || (props.page.footerYields === true && yielding());
  const barFixed = () => !cramped() || Boolean(props.page.selection);
  const actionsWidth = signal(0);
  const instead = slot(() => host?.instead?.());
  const pinned = slot(() => props.page.pinned);
  const hasFooter = signal(false);
  const variant = () => props.page.variant ?? "root";
  const isRoot = () => variant() === "root";
  const fade = (from: number, to: number) => scroller.value.interpolate({ inputRange: [from, to], outputRange: [0, 1] });
  const topInset = () => (isRoot() && barFixed() ? BAR : 0);
  /** 二级页头部的名称已经滚到标题栏下面。 */
  const covered = signal(false);
  const cover = coveredBy(topInset, covered);
  const onScroll = () => (variant() === "pushed" && props.page.compactTitle !== undefined ? cover : undefined);
  const hasDock = () => props.page.dock ?? host?.dock ?? false;
  const embedded = () => props.page.embedded ?? host?.embedded ?? false;
  /** 多选的操作条接替底部栏时是同一个位置、同一种玻璃的长条，没有底部栏时是页底实底；其余的操作区是浮着的玻璃按钮。 */
  const footerLook = (): FooterLook => (!props.page.selection ? "buttons" : hasDock() && !hasRail() ? "bar" : "solid");
  /** 操作区盖住内容末尾的高度；实底的，以及正在输入时，排在内容下面，不盖。 */
  const footerHeight = signal(0);
  const footerNotes = signal(0);
  const footerCover = () => (footerLook() === "solid" || typing() || footerHidden() ? 0 : footerHeight());
  const bottomInset = () => {
    if (hasFooter()) return footerCover() + 24;
    return hasDock() ? dockInset() + 12 : bottomSafeArea() + 24;
  };
  const scrollbarInset = () => ({ top: topInset(), bottom: hasFooter() ? footerCover() : hasDock() ? dockInset() : 0 });

  const Actions = () => (
    <View class="-mr-3 shrink-0 flex-row items-center" onLayout={({ bounds }) => actionsWidth.set(Math.max(0, bounds.size.width - 12))}>
      <BarActions items={props.page.actions} />
    </View>
  );

  /** 二级页的返回、标题与动作：平时固定在内容上方，让位时是内容的第一行。 */
  const TitleBar = () => (
    <View class={`flex-row items-center gap-1 ${PAGE_COLUMN} ${PAGE_MARGIN}`} style={{ height: BAR }}>
      <If when={hasBack()}>
        <View class="-ml-3">
          <IconButton icon="arrow-left" label={uiStrings().back} onPress={leave} />
        </View>
      </If>
      <View class="min-w-0 flex-1">
        <Text variant="body-strong" lines={1} ellipsis="middle" maxScale={1.6} header>
          {(covered() ? props.page.compactTitle : undefined) ?? props.page.title}
        </Text>
      </View>
      <Actions />
    </View>
  );

  /** 内容滚到下面时，固定部分的下沿出现一条线。 */
  const ScrollEdge = () => <View class="absolute bottom-0 left-0 right-0 bg-border" style={{ height: hairline(), opacity: fade(0, 8) }} />;

  const heading = () => (
    <>
      <If when={variant() === "pushed" && !barFixed()}>
        <TitleBar />
      </If>
      <If when={isRoot()}>
        <View class={`justify-center ${PAGE_COLUMN} ${PAGE_MARGIN}`} style={{ height: BAR }}>
          <View style={{ marginRight: actionsWidth() }}>
            <Text variant="title" lines={1} fit={0.5}>
              {props.page.title}
            </Text>
          </View>
        </View>
      </If>
      <View class={`items-start gap-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
        {props.page.tag}
        {instead.filled() ? undefined : props.page.banner}
      </View>
    </>
  );

  return (
    <PageFrameContext.Provider value={{ scroller, header: heading, topInset, bottomInset, scrollbarInset, onScroll }}>
      <View
        class="@container flex-1 bg-background"
        style={{
          paddingTop: safeArea().top,
          // 有侧栏时左缘由它避让；双栏内由 `SplitPane` 避让。
          paddingLeft: embedded() || hasRail() ? 0 : safeArea().left,
          paddingRight: embedded() ? 0 : safeArea().right,
          paddingBottom: hasFooter() || (typing() && variant() !== "bare") ? keyboardPadding() : 0,
        }}
        onFocusIn={() => focused.set(true)}
        onFocusOut={() => focused.set(false)}
      >
        <If when={variant() === "pushed" && barFixed()}>
          <View>
            <TitleBar />
            <If when={!pinned.filled()}>
              <ScrollEdge />
            </If>
            <If when={props.page.selection}>{(selection) => <SelectionBar selection={selection()} />}</If>
          </View>
        </If>
        <If when={pinned.filled()}>
          <View>
            <View class={`pb-2 pt-1 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>{pinned.view()}</View>
            <If when={variant() === "pushed"}>
              <ScrollEdge />
            </If>
          </View>
        </If>
        <View class="min-h-0 flex-1">
          <If when={instead.filled() || (props.page.scroll !== false && variant() !== "bare")} else={props.page.children}>
            <Scroll
              ref={(node: ScrollRef) => scroller.attach(node)}
              class="flex-1"
              scrollValue={scroller.value}
              scrollbarInset={scrollbarInset()}
              contentOffset={scroller.start}
              scrollEventThrottle={SCROLL_REPORT_MS}
              onScroll={onScroll()}
              onScrollDragStart={scroller.onDragStart}
              onScrollEnd={({ offset }) => void scroller.onRest(offset.y)}
              keyboardDismissMode="on-drag"
              keyboardShouldPersistTaps="handled"
              refreshing={props.page.refreshing ?? false}
              onRefresh={props.page.onRefresh ? () => props.page.onRefresh?.() : undefined}
            >
              {heading()}
              <View
                class={`pt-4 ${PAGE_COLUMN} ${props.page.padded === false ? "" : `gap-6 ${PAGE_MARGIN}`}`}
                style={{ paddingBottom: bottomInset() }}
              >
                {instead.filled() ? instead.view() : props.page.children}
              </View>
            </Scroll>
          </If>
          <If when={isRoot() && barFixed()}>
            <View class="absolute left-0 right-0 top-0" style={{ height: BAR, pointerEvents: "box-none" }}>
              {/* 底色先盖住滚上来的大标题，紧凑标题随后显出。 */}
              <View class="absolute inset-0 bg-background" style={{ opacity: fade(0, 24), pointerEvents: "none" }} />
              <View class={`flex-1 flex-row items-center gap-1 ${PAGE_COLUMN} ${PAGE_MARGIN}`} style={{ pointerEvents: "box-none" }}>
                <View class="min-w-0 flex-1" style={{ opacity: fade(24, 48), pointerEvents: "none" }} accessibilityElementsHidden>
                  <Text variant="body-strong" lines={1} fit={0.6} maxScale={1.6} numeric>
                    {props.page.compactTitle ?? props.page.title}
                  </Text>
                </View>
                <Actions />
              </View>
              <View class="absolute bottom-0 left-0 right-0 bg-border" style={{ height: hairline(), opacity: fade(24, 48), pointerEvents: "none" }} />
              <If when={props.page.selection}>{(selection) => <SelectionBar selection={selection()} />}</If>
            </View>
          </If>
        </View>
        <FloatingActions.Provider value={footerLook() === "buttons"}>
          <FooterNotes.Provider value={footerNotes}>
            <FooterSlot
              page={props.page}
              empty={instead.filled()}
              shown={hasFooter}
              hidden={footerHidden()}
              typing={typing()}
              height={footerHeight}
              noted={footerNotes() > 0}
              look={footerLook()}
            />
          </FooterNotes.Provider>
        </FloatingActions.Provider>
      </View>
    </PageFrameContext.Provider>
  );
}

type FooterLook = "buttons" | "bar" | "solid";

/** 渐隐从操作区上方多高处开始。 */
const EDGE_RISE = 16;

/**
 * 滚到操作区后面的内容渐隐成页面底色，按钮上的字才看得清；作用同 iOS 的滚动边缘效果。
 * 只有玻璃按钮时渐隐得慢，看得见内容从后面滚过；有文字时在文字上沿之前就要全部隐去，不然两层字叠在一起。
 */
function scrollEdge(noted: boolean, height: number): string {
  if (!noted) return "linear-gradient(to top, #000 40%, transparent)";
  const solid = 1 - (EDGE_RISE + 12) / (height + EDGE_RISE);
  return `linear-gradient(to top, #000 ${Math.round(solid * 100)}%, transparent)`;
}

interface FooterProps {
  hidden: boolean;
  /** 正在页面里输入：玻璃按钮排到内容下面，不然滚动视图会让输入框停在它们后面。 */
  typing: boolean;
  look: FooterLook;
  height: Signal<number>;
  /** 按钮上方有没有文字。 */
  noted: boolean;
}

/** 内容在这里新建，里面的按钮才读得到 `FloatingActions`；有没有内容告诉页面，由它留出位置。 */
function FooterSlot(props: FooterProps & { page: PageProps; empty: boolean; shown: Signal<boolean> }): JSX.Element {
  const footer = slot(() => (props.empty ? undefined : props.page.footer));
  effect(() => props.shown.set(footer.filled()));
  return (
    <If when={footer.filled()}>
      <Footer hidden={props.hidden} typing={props.typing} height={props.height} noted={props.noted} look={props.look}>
        {footer.view()}
      </Footer>
    </If>
  );
}

/** 收起时只是不显示，里面的状态还在。 */
function Footer(props: FooterProps & { children: JSX.Element }): JSX.Element {
  const host = PageHostContext();
  effect(() => host?.onFooter(props.hidden ? 0 : props.height()));
  cleanup(() => host?.onFooter(0));
  /** 浮着的操作条进场：底部栏同时往下离开。 */
  const presence = createAnimatedValue(0);
  effect(() => {
    if (props.look === "bar") void settle(presence, 1);
    else presence.set(0);
  });
  const Solid = () => (
    <View
      class="border-border bg-background pt-3"
      style={{
        display: props.hidden ? "none" : "flex",
        borderTopWidth: hairline(),
        paddingBottom: 12 + (keyboardHeight() > 0 ? 0 : safeArea().bottom),
      }}
      onLayout={({ bounds }) => props.height.set(bounds.size.height)}
    >
      <View class={`gap-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>{props.children}</View>
    </View>
  );
  const Buttons = () => (
    <View
      class={props.typing ? "" : "absolute bottom-0 left-0 right-0"}
      style={{
        display: props.hidden ? "none" : "flex",
        flexDirection: "column",
        paddingBottom: props.typing && keyboardHeight() > 0 ? 12 : dockOffset(),
        pointerEvents: "box-none",
      }}
      onLayout={({ bounds }) => props.height.set(bounds.size.height)}
    >
      <View
        class="absolute bottom-0 left-0 right-0 bg-background"
        style={{ top: -EDGE_RISE, maskImage: scrollEdge(props.noted, props.height()), pointerEvents: "none" }}
      />
      <View class={`gap-2 pt-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`} style={{ pointerEvents: "box-none" }}>
        {props.children}
      </View>
    </View>
  );
  return (
    <If when={props.look === "bar"} else={<If when={props.look === "buttons"} else={<Solid />}>{() => <Buttons />}</If>}>
      <View
        class="absolute bottom-0 left-0 right-0 items-center"
        style={{
          paddingBottom: dockOffset(),
          paddingLeft: Math.max(DOCK_MARGIN, safeArea().left),
          paddingRight: Math.max(DOCK_MARGIN, safeArea().right),
          pointerEvents: "box-none",
          translate: [0, presence.interpolate({ inputRange: [0, 1], outputRange: [DOCK_HEIGHT + dockOffset(), 0] })],
        }}
        onLayout={({ bounds }) => props.height.set(bounds.size.height)}
      >
        <View class="w-full max-w-120 justify-center rounded-[28px] px-2 py-1 shadow-glass" style={{ minHeight: DOCK_HEIGHT }}>
          <GlassBed class="rounded-[28px]" />
          {props.children}
        </View>
      </View>
    </If>
  );
}

/** 盖在标题栏上，大标题与列表位置不动。 */
function SelectionBar(props: { selection: PageSelection }): JSX.Element {
  const host = PageHostContext();
  effect(() => {
    if (host && !host.active()) return;
    BackHandler.on("press", () => {
      props.selection.onDone();
      return true;
    });
  });
  return (
    <View class="absolute inset-0 bg-background" testID="selection-bar">
      <View class={`flex-1 flex-row items-center gap-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
        <View class="-ml-3">
          <Button variant="ghost" size="sm" label={uiStrings().done} onPress={() => props.selection.onDone()} />
        </View>
        <View class="min-w-0 flex-1" accessibilityLiveRegion="polite">
          <Text variant="body-strong" lines={1} fit={0.7} maxScale={1.6} align="center" numeric header>
            {props.selection.title}
          </Text>
        </View>
        <View class="-mr-3">
          <Button
            variant="ghost"
            size="sm"
            label={props.selection.allSelected ? uiStrings().deselectAll : uiStrings().selectAll}
            onPress={() => props.selection.onSelectAll(!props.selection.allSelected)}
          />
        </View>
      </View>
      <View class="absolute bottom-0 left-0 right-0 bg-border" style={{ height: hairline() }} />
    </View>
  );
}
