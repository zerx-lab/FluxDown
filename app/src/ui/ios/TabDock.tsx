// iOS 手机的主导航：系统标签栏、右侧的新建按钮、有传输时上方的胶囊。
// 标签栏在导航栈外面，进二级页时由系统带走；按钮与胶囊放在根页里（`DockFloat`），随页面推走、跟着侧滑回来。
import type { Accessor, AnimatedValue, JSX, ViewRef } from "nsh";
import { cleanup, computed, createAnimatedValue, effect, signal, token, untracked, View } from "nsh";
import { Button as BaseButton, Tab, Tabs } from "nsh/base";
import { TabBar, type TabBarItem } from "nsh/mobile";
import { duration, ease } from "../../theme";
import { keyboardHeight } from "../env";
import { Icon } from "../Icon";
import type { IconName } from "../icons.gen";
import { ContextMenu } from "../menus";
import { readableGlass } from "./controlsButton";
import { badgeText, type DockProps, type NavItem, type NavProgress, navItemName } from "../navItem";
import { ProgressLine } from "../progress";
import { SYMBOLS } from "../symbols";
import { Text } from "../Text";
import { barHeight, CAPSULE_HEIGHT, capsuleShown, EDGE, GAP, pillBottom, pillHeight, tabDockHeight } from "./TabDockFrame";

/** 选中时换成填充的图标；系统没有填充版本的不列，两种状态用同一个。 */
const FILLED: Partial<Record<IconName, string>> = {
  download: "arrow.down.circle.fill",
  settings: "gearshape.fill",
  folders: "folder.fill",
};

/** 胶囊进场时上移的距离。 */
const RISE = 12;

interface CapsuleState {
  /** 有传输；退场中的不算。 */
  active: Accessor<boolean>;
  /** 画在屏幕上的内容，退场放完才没有。 */
  shown: Accessor<NavProgress | null>;
  presence: AnimatedValue;
}

/** 打开着的标签栏。各根页里的按钮与胶囊都从这里取，换标签时是同一份，不重新进场。 */
const openDock = signal<{ nav: DockProps; capsule: CapsuleState } | null>(null);

/** 多选与键盘弹出时，底部三件一起离场。 */
const isAway = (nav: DockProps): boolean => nav.visible === false || keyboardHeight() > 0;

export function TabDock(props: DockProps): JSX.Element {
  const dock = { nav: props, capsule: createCapsule(() => props.progress ?? null) };
  openDock.set(dock);
  cleanup(() => {
    if (untracked(openDock) === dock) openDock.set(null);
  });
  // 名称与角标都没变就不重建：重建会打断正在标签栏上滑动的手指。
  const items = computed(() => systemItems(props.items), {
    equals: (previous, next) => JSON.stringify(previous) === JSON.stringify(next),
  });
  return (
    <Strip away={isAway(props)} unreachable={props.pushed === true}>
      {/* 系统标签栏把圆点读成符号，也不接受另起的读屏名称：点按落在它身上，读屏用下面这一组。 */}
      <Tabs
        orientation="horizontal"
        accessibilityLabel={props.accessibilityLabel}
        class="absolute flex-row"
        style={{ left: EDGE, right: EDGE + pillHeight() + GAP, bottom: pillBottom(), height: pillHeight() }}
      >
        <Each of={props.items} key={(item) => item.key}>
          {(item) => (
            <Tab
              selected={item().key === props.selected}
              accessibilityLabel={navItemName(item())}
              onPress={() => props.onSelect(item().key)}
              class="flex-1"
            />
          )}
        </Each>
      </Tabs>
      {/* 进二级页时导航栈自己来找标签栏，只往下找四层视图：与导航栈的共同上级到它之间最多隔两层，再包一层就不会离场。 */}
      <View
        class="absolute bottom-0 left-0"
        style={{ right: pillHeight() + GAP, pointerEvents: "box-none" }}
        accessibilityElementsHidden
        testID="dock"
      >
        <TabBar
          items={items()}
          selectedIndex={props.items.findIndex((item) => item.key === props.selected)}
          onChange={({ index }) => {
            const item = props.items[index];
            if (item) props.onSelect(item.key);
          }}
          onLayout={({ bounds }) => {
            if (bounds.size.height > 0) barHeight.set(bounds.size.height);
          }}
          testID="tab-bar"
        />
      </View>
    </Strip>
  );
}

/** 系统标签栏的各项。 */
export function systemItems(items: readonly NavItem[]): TabBarItem[] {
  return items.map((item) => ({
    title: item.label,
    icon: SYMBOLS[item.icon],
    selectedIcon: FILLED[item.icon],
    badge: badgeText(item),
  }));
}

export interface DockFloatProps {
  /** 页面的滚动视图：内容从底部三件下面穿过时，按系统的样子淡出。 */
  scroll?: ViewRef | null;
}

/** 根页里的新建按钮与传输胶囊，放在页面内容的最后。没有打开的标签栏时什么也不画。 */
export function DockFloat(props: DockFloatProps): JSX.Element {
  return (
    <If when={openDock()}>
      {(dock) => (
        <Strip away={isAway(dock().nav)} scroll={props.scroll}>
          <TransferCapsule state={dock().capsule} />
          <NewButton nav={dock().nav} />
        </Strip>
      )}
    </If>
  );
}

/** 贴着屏幕底边的一条，正好盖住底部三件：标签栏与页面里的两件各用一条，高度相同，离场时才同步。 */
function Strip(props: { away: boolean; unreachable?: boolean; scroll?: ViewRef | null; children: JSX.Element }): JSX.Element {
  const off = () => props.away || props.unreachable === true;
  return (
    <View
      class={`absolute bottom-0 left-0 right-0 mx-auto max-w-120 transition duration-200 ease-out ${props.away ? "translate-y-full opacity-0 motion-reduce:translate-y-0" : ""}`}
      style={{ height: tabDockHeight(), pointerEvents: off() ? "none" : "box-none" }}
      accessibilityElementsHidden={off()}
      ios={{ scrollEdgeElement: props.scroll ? { scrollView: props.scroll, edge: "bottom" } : undefined }}
    >
      {props.children}
    </View>
  );
}

function NewButton(props: { nav: DockProps }): JSX.Element {
  return (
    <View class="absolute" style={{ right: EDGE, bottom: pillBottom() }}>
      <ContextMenu popover items={props.nav.newMenu ?? []}>
        <BaseButton
          onPress={() => props.nav.onNew()}
          accessibilityLabel={props.nav.newLabel}
          class="items-center justify-center rounded-full text-primary-foreground"
          style={{ width: pillHeight(), height: pillHeight(), glassEffect: "regular interactive", glassTintColor: token("primary") }}
        >
          <Icon name="plus" size={32} />
        </BaseButton>
      </ContextMenu>
    </View>
  );
}

function TransferCapsule(props: { state: CapsuleState }): JSX.Element {
  const { active, shown, presence } = props.state;
  return (
    <If when={shown()}>
      {(progress) => (
        <View
          class="absolute"
          style={{
            left: EDGE,
            right: EDGE + pillHeight() + GAP,
            bottom: barHeight() + GAP,
            opacity: presence,
            translate: [0, presence.interpolate({ inputRange: [0, 1], outputRange: [RISE, 0] })],
            pointerEvents: active() ? "box-none" : "none",
          }}
        >
          <BaseButton
            onPress={() => progress().onPress()}
            accessibilityLabel={progress().label}
            accessibilityValue={progress().value === null ? undefined : { min: 0, max: 100, now: Math.round(progress().value! * 100) }}
            class="justify-center gap-1.5 rounded-full px-6"
            style={{ ...readableGlass("regular interactive"), height: CAPSULE_HEIGHT }}
            testID="transfer-capsule"
          >
            <Text variant="meta" weight="medium" numeric lines={1} fit={0.8} maxScale={1.2} align="center">
              {progress().text}
            </Text>
            <View accessibilityElementsHidden>
              <ProgressLine value={progress().value} accessibilityLabel={progress().label} height={2} />
            </View>
          </BaseButton>
        </View>
      )}
    </If>
  );
}

function createCapsule(progress: () => NavProgress | null): CapsuleState {
  const active = computed(() => progress() !== null);
  /** 传输停下后留着最后的数值，退场时不变成空的。 */
  const last = computed<NavProgress | null>((previous) => progress() ?? previous ?? null);
  const mounted = signal(untracked(active));
  const presence = createAnimatedValue(untracked(active) ? 1 : 0);
  effect(() => {
    const on = active();
    capsuleShown.set(on);
    untracked(() => {
      if (on) {
        mounted.set(true);
        void ease(presence, 1, duration.base);
      } else if (mounted()) {
        void leave();
      }
    });
  });
  const leave = async () => {
    const finished = await ease(presence, 0, duration.fast);
    if (finished && !untracked(active)) mounted.set(false);
  };
  cleanup(() => capsuleShown.set(false));
  return { active, shown: () => (mounted() ? last() : null), presence };
}
