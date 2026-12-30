// iOS 的页面：标题、返回、按钮与侧滑都由系统标题栏负责，内容从它下面滚过，边缘由系统渐隐。
// 底部操作区浮在内容上；根页的新建按钮也在页面里，跟着转场一起走。
import type { HeaderItem, JSX, ListRef, PanEvent, ScrollRef, Signal } from "nsh";
import { cleanup, computed, effect, safeArea, safeAreaInsets, Scroll, signal, token, untracked, View } from "nsh";
import { createNavStack, NavPage, NavStack } from "nsh/base";
import { BarActions } from "../BarActions";
import { FloatingActions } from "../Button";
import { dockInset, hasRail, isCramped, isWide, keyboardHeight } from "../env";
import { PAGE_COLUMN, PAGE_MARGIN, PageHostContext, type PageProps } from "../pageHost";
import { coveredBy, createScroller, followTop, PageFrameContext, SCROLL_REPORT_MS } from "../pageScroll";
import { slot } from "../slot";
import { createYielding } from "../revealTyping";
import { uiStrings } from "../strings";
import type { BarAction } from "../types";
import { useHeaderItems } from "./headerItems";
import { createLargeTitle, type LargeTitle } from "./largeTitle";
import { aboveKeyboard } from "./menusKeyboard";
import { DockFloat } from "./TabDock";

/** 内容末尾与浮在上面的东西之间的距离。 */
const GAP = 16;

/** 从屏幕边缘拖过这么远，或甩得这么快，算一次返回。 */
const SWIPE_DISTANCE = 80;
const SWIPE_VELOCITY = 300;

/** 单行标题栏的高度。系统在页面推入之后才报告，之前按上一次的排，内容不会跳一下。 */
let barHeight = 54;

export function SystemPage(props: PageProps): JSX.Element {
  const host = PageHostContext();
  return (
    <If when={props.embedded ?? host?.embedded} else={<StackPage page={props} />}>
      <OwnStack page={props} />
    </If>
  );
}

/** 外面没有导航栈的页自己带一个，才有系统标题栏。 */
function OwnStack(props: { page: PageProps }): JSX.Element {
  const stack = createNavStack([null]);
  return (
    <NavStack state={stack} class="flex-1">
      {() => <StackPage page={props.page} standalone />}
    </NavStack>
  );
}

function StackPage(props: { page: PageProps; standalone?: boolean }): JSX.Element {
  const host = PageHostContext();
  const isRoot = () => (props.page.variant ?? "root") === "root";
  // 占满宽窗口的页，内容是居中的一栏，系统的大标题却贴着左边：改用居中的单行标题。
  const isLarge = () => isRoot() && (Boolean(host?.column) || !isWide());
  const hasDock = () => props.page.dock ?? host?.dock ?? false;
  const largeTitle = createLargeTitle();
  /** 二级页头部的名称已经滚到标题栏下面。 */
  const covered = signal(false);
  const selection = () => props.page.selection ?? null;
  const pops = () => selection() === null && props.page.popOnBack !== false && !host?.held();
  const back = () => {
    const selecting = untracked(selection);
    if (selecting) selecting.onDone();
    else if (props.page.popOnBack === false) props.page.onBackPress?.();
    else if (props.page.onBack) props.page.onBack();
    else host?.onBack?.();
  };

  const title = () => {
    const selecting = selection();
    if (selecting) return selecting.title;
    return (largeTitle.collapsed() || covered() ? props.page.compactTitle : undefined) ?? props.page.title;
  };
  const leading = (): BarAction[] => {
    const selecting = selection();
    if (selecting) {
      const { allSelected, onSelectAll } = selecting;
      const label = allSelected ? uiStrings().deselectAll : uiStrings().selectAll;
      return [{ id: "select-all", label, onPress: () => onSelectAll(!allSelected) }];
    }
    // 自己带的导航栈里只有这一页，系统不给返回按钮。
    if (props.standalone && props.page.onBack) return [{ id: "back", icon: "chevron-left", label: uiStrings().back, onPress: back }];
    return [];
  };
  const trailing = (): readonly BarAction[] => {
    const selecting = selection();
    return selecting ? [{ id: "done", label: uiStrings().done, onPress: selecting.onDone }] : (props.page.actions ?? []);
  };
  const leftItems = useHeaderItems(leading, "left");
  const rightItems = useHeaderItems(trailing, "right");
  const done: HeaderItem[] = [{ key: "done", systemItem: "done", onPress: () => untracked(selection)?.onDone() }];

  return (
    <NavPage
      title={title()}
      headerVisible={props.page.variant !== "bare"}
      headerLargeTitle={isLarge() && largeTitle.on()}
      headerTransparent
      headerShadowVisible={false}
      headerBackVisible={selection() === null}
      headerStyle={{ tintColor: selection() === null ? undefined : token("primary") }}
      hidesBottomBarWhenPushed={!hasDock()}
      animation={host?.instant() ? "none" : "default"}
      popOnBack={pops()}
      onBackPress={() => {
        // 放行的返回也会通知。
        if (!untracked(pops)) back();
      }}
      // 真机的标题栏只用 `ios` 里的数据；这两组视图不显示，界面测试靠它们按到按钮。
      headerLeft={<BarActions items={leading()} />}
      headerRight={<BarActions items={trailing()} />}
      ios={{ headerLeftItems: leftItems(), headerRightItems: selection() === null ? rightItems() : done }}
    >
      <PageBody page={props.page} largeTitle={isLarge() ? largeTitle : null} covered={covered} dock={hasDock()} onSwipeBack={back} />
    </NavPage>
  );
}

function PageBody(props: {
  page: PageProps;
  largeTitle: LargeTitle | null;
  covered: Signal<boolean>;
  dock: boolean;
  onSwipeBack: () => void;
}): JSX.Element {
  const host = PageHostContext();
  const isBare = () => props.page.variant === "bare";
  const reported = safeAreaInsets();
  /** 页面四边要让开的宽度；上边含标题栏。 */
  const insets = computed(() => {
    const now = reported();
    if (props.largeTitle !== null || isBare()) return now;
    const bar = now.top - safeArea().top;
    // 还没把标题栏算进来，给的是整个窗口的安全区：左边由侧栏让开，左栏的右边也不挨着屏幕边缘。
    if (bar <= 0) {
      const { top, right, bottom, left } = safeArea();
      return { top: top + barHeight, right: host?.column === "list" ? 0 : right, bottom, left: hasRail() ? 0 : left };
    }
    barHeight = bar;
    return now;
  });
  effect(() => props.largeTitle?.measure(reported().top));
  effect(() => host?.onSelecting(Boolean(props.page.selection)));

  const scroller = createScroller(host?.scroll, {
    scrollToTop: (view, animated) => {
      if (props.largeTitle) props.largeTitle.scrollToTop(view, animated);
      // 要给准确的顶端：给得更远虽然也停在顶端，之后挂上的列表却按那个位置算可见的行，一行都不画。
      else view.scrollTo({ y: -untracked(topInset), animated });
    },
    onDragStart: () => props.largeTitle?.cancel(),
    onRest: (offset) => props.largeTitle?.onRest(offset),
  });
  followTop(
    scroller,
    () => host?.toTop() ?? 0,
    () => props.page.contentKey,
  );

  // 正在这一页里输入；面板里的输入不算。换到另一个输入框时会先失去焦点，等键盘收起才算输完。
  const focused = signal(false);
  const typing = computed<boolean>((was = false) => focused() || (was && keyboardHeight() > 0));
  const yielding = createYielding(typing);
  const typingPinned = signal(false);
  const instead = slot(() => host?.instead?.());
  const pinned = slot(() => props.page.pinned);
  const pinnedHeight = signal(0);
  const footerHeight = signal(0);
  const topInset = () => insets().top + (pinned.filled() ? pinnedHeight() : 0);
  const cover = coveredBy(topInset, untracked(() => props.covered));
  const onScroll = () => (props.page.variant === "pushed" && props.page.compactTitle !== undefined ? cover : undefined);
  const bottomInset = () => {
    // 键盘盖住滚动内容时，只有焦点在内容里面系统才替它让开。
    if (typingPinned() && keyboardHeight() > 0) return keyboardHeight() + GAP;
    if (footerHeight() > 0) return footerHeight() + GAP;
    return props.dock ? dockInset() + GAP : insets().bottom + 24;
  };
  // 大标题页的标题栏与底部安全区由系统加上，其余页面自己加。
  const contentInset = () =>
    props.largeTitle
      ? { top: topInset() - insets().top + props.largeTitle.room(), bottom: bottomInset() - insets().bottom }
      : { top: topInset(), bottom: bottomInset() };
  const scrollbarInset = () => {
    const { top, bottom } = contentInset();
    return { top: props.largeTitle ? 0 : top, bottom: bottom - GAP };
  };
  /** 有自带滚动的列表：它铺满整页，从标题栏下面穿过。没有时内容放在标题栏与操作区之间。 */
  const lists = signal(0);

  const heading = () => (
    <View class={`items-start gap-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
      {props.page.tag}
      {instead.filled() ? undefined : props.page.banner}
    </View>
  );

  const swipe = untracked(() => props.largeTitle === null)
    ? {
        panActivation: { edge: "left" as const },
        // 能直接返回时由系统的侧滑接手，轮不到它。
        onPanEnd: ({ cancelled, translation, velocity }: PanEvent) => {
          if (!cancelled && (translation.x > SWIPE_DISTANCE || velocity.x > SWIPE_VELOCITY)) props.onSwipeBack();
        },
      }
    : {};

  return (
    <PageFrameContext.Provider
      value={{
        scroller,
        header: heading,
        topInset,
        bottomInset,
        contentInset,
        scrollbarInset,
        onScroll,
        onList: () => {
          lists.update((count) => count + 1);
          cleanup(() => lists.update((count) => count - 1));
        },
      }}
    >
      <View
        class="@container flex-1 bg-background"
        style={{ paddingLeft: insets().left, paddingRight: insets().right }}
        onFocusIn={() => focused.set(true)}
        onFocusOut={() => focused.set(false)}
        {...swipe}
      >
        <View class="min-h-0 flex-1">
          <If
            when={instead.filled() || (props.page.scroll !== false && !isBare())}
            else={
              <View
                class="min-h-0 flex-1"
                style={{
                  paddingTop: lists() > 0 ? 0 : topInset(),
                  paddingBottom: lists() > 0 || isBare() ? 0 : aboveKeyboard(footerHeight()),
                }}
              >
                {props.page.children}
              </View>
            }
          >
            <Scroll
              ref={(node: ScrollRef) => scroller.attach(node)}
              class="flex-1"
              contentInset={contentInset()}
              scrollbarInset={scrollbarInset()}
              contentOffset={scroller.start}
              scrollEventThrottle={SCROLL_REPORT_MS}
              onScroll={onScroll()}
              onScrollDragStart={scroller.onDragStart}
              onScrollEnd={({ offset }) => void scroller.onRest(offset.y)}
              keyboardDismissMode="interactive"
              keyboardShouldPersistTaps="handled"
              refreshing={props.page.refreshing ?? false}
              onRefresh={props.page.onRefresh ? () => props.page.onRefresh?.() : undefined}
            >
              {heading()}
              <View class={`pt-4 ${PAGE_COLUMN} ${props.page.padded === false ? "" : `gap-6 ${PAGE_MARGIN}`}`}>
                {instead.filled() ? instead.view() : props.page.children}
              </View>
            </Scroll>
          </If>
          <If when={pinned.filled()}>
            <View
              class="absolute left-0 right-0 top-0"
              style={{ paddingTop: insets().top, pointerEvents: "box-none" }}
              ios={{ scrollEdgeElement: edge(scroller.view(), "top") }}
              onFocusIn={() => typingPinned.set(true)}
              onFocusOut={() => typingPinned.set(false)}
            >
              <View class={`pb-2 pt-1 ${PAGE_COLUMN} ${PAGE_MARGIN}`} onLayout={({ bounds }) => pinnedHeight.set(bounds.size.height)}>
                {pinned.view()}
              </View>
            </View>
          </If>
          <FloatingActions.Provider value={true}>
            <Footer
              page={props.page}
              empty={instead.filled()}
              // 矮窗口里给输入框让位；有原位编辑的页，正在输入就让。
              hidden={(typing() && isCramped()) || (props.page.footerYields === true && yielding())}
              scroll={scroller.view()}
              height={footerHeight}
              bottom={insets().bottom}
            />
          </FloatingActions.Provider>
          <If when={props.dock && !hasRail()}>
            <DockFloat scroll={scroller.view()} />
          </If>
        </View>
      </View>
    </PageFrameContext.Provider>
  );
}

const edge = (scrollView: ScrollRef | ListRef | null, side: "top" | "bottom") =>
  scrollView === null ? undefined : { scrollView, edge: side };

/** 底部操作区：浮在内容末尾之上，跟着键盘走。收起时只是不显示，里面的状态还在。 */
function Footer(props: {
  page: PageProps;
  empty: boolean;
  hidden: boolean;
  scroll: ScrollRef | ListRef | null;
  /** 盖住内容的高度，不含键盘；没有操作区时为 0。 */
  height: Signal<number>;
  /** 底部安全区。 */
  bottom: number;
}): JSX.Element {
  const host = PageHostContext();
  const footer = slot(() => (props.empty ? undefined : props.page.footer));
  const content = signal(0);
  /** 离屏幕底边的距离；键盘弹出时是离键盘的距离。主屏幕指示条允许它压进安全区一部分。 */
  const rest = () => (keyboardHeight() > 0 ? 12 : Math.max(GAP, props.bottom - 10));
  effect(() => {
    const height = footer.filled() && !props.hidden && content() > 0 ? content() + rest() : 0;
    props.height.set(height);
    host?.onFooter(height);
  });
  cleanup(() => host?.onFooter(0));
  return (
    <If when={footer.filled()}>
      <View
        class="absolute bottom-0 left-0 right-0"
        style={{
          display: props.hidden ? "none" : "flex",
          paddingBottom: aboveKeyboard(rest()),
          pointerEvents: "box-none",
        }}
        ios={{ scrollEdgeElement: edge(props.scroll, "bottom") }}
      >
        <View
          class={`gap-2 pt-3 ${PAGE_COLUMN} ${PAGE_MARGIN}`}
          style={{ pointerEvents: "box-none" }}
          onLayout={({ bounds }) => content.set(bounds.size.height)}
        >
          {footer.view()}
        </View>
      </View>
    </If>
  );
}
