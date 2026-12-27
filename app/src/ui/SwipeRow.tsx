// 可横向滑动的列表行。右滑越过触发点松手即执行；左滑停在露出按钮的位置，再点一次或滑到底执行。
// 位移由原生手势直接驱动；纵向滚动、系统边缘返回与它的取舍也由原生判定，不会互相抢。
// 每个动作都要在行的菜单里有同样的一项。
import type { GestureResponderEvent, JSX, PanEvent } from "nsh";
import { cleanup, createAnimatedValue, effect, signal, untracked, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { settle } from "../theme/motion";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { armedSide, REVEAL, type SwipeSide, staysOpen } from "./swipe";
import { Text } from "./Text";

export interface SwipeAction {
  label: string;
  icon: IconName;
  /** 默认 `primary`。 */
  tone?: "primary" | "neutral" | "destructive";
  /**
   * `press`：点了露出的按钮；`swipe`：滑过触发点后松手。
   * 滑动容易误触：设为免确认的危险动作只在 `press` 时直接执行，`swipe` 仍要询问。
   */
  onTrigger: (by: "press" | "swipe") => void;
}

export interface SwipeRowProps {
  /** 这一行是谁；`List` 复用行视图换成另一项时自动收回。 */
  id: string;
  /** 手指向右滑：越过触发点松手即执行（暂停 / 继续）。 */
  leading?: SwipeAction;
  /** 手指向左滑：露出按钮，再点或滑到底执行（删除）。 */
  trailing?: SwipeAction;
  /** 只读、多选时关闭滑动。 */
  disabled?: boolean;
  /** 行所在的底色，滑动时盖住后面的动作；默认 `background`。停用时不铺，透出外层的选中底色。 */
  surface?: "background" | "card";
  children: JSX.Element;
}

const LOOKS = {
  primary: { idle: "bg-primary-soft text-primary", armed: "bg-primary text-primary-foreground" },
  neutral: { idle: "bg-muted text-foreground", armed: "bg-border text-foreground" },
  destructive: { idle: "bg-destructive text-destructive-foreground", armed: "bg-destructive text-destructive-foreground" },
};

/** 同一时间只有一行露出动作。 */
let closeOpenRow: (() => void) | undefined;

/** 收回露出动作的行；列表开始滚动时调用（`onScrollDragStart={closeSwipeRows}`，`Page` 自带的滚动已接好）。 */
export function closeSwipeRows(): void {
  closeOpenRow?.();
}

export function SwipeRow(props: SwipeRowProps): JSX.Element {
  const x = createAnimatedValue(0);
  const open = signal(false);
  const armed = signal<SwipeSide | null>(null);
  /** 第一次拖动时才创建后面的动作，静止的长列表不为它付出节点。 */
  const touched = signal(false);
  let width = 0;
  /** 手指按下的位置与当时行的位移。 */
  let fingerFrom = 0;
  let rowFrom = 0;

  const enabled = () => !props.disabled && (props.leading !== undefined || props.trailing !== undefined);
  const forget = () => {
    if (closeOpenRow === close) closeOpenRow = undefined;
  };
  const rest = (opened: boolean, velocity = 0) => {
    open.set(opened);
    if (opened) closeOpenRow = close;
    else forget();
    void settle(x, opened ? -REVEAL : 0, velocity);
  };
  const close = () => rest(false);
  const reset = () => {
    x.set(0);
    armed.set(null);
    open.set(false);
    touched.set(false);
    forget();
  };
  cleanup(forget);

  let shownId = untracked(() => props.id);
  effect(() => {
    const id = props.id;
    // 先读再比较：换成别的行的那一次也要记住这个依赖，否则之后停用时不收回。
    const on = enabled();
    if (id === shownId && on) return;
    shownId = id;
    untracked(reset);
  });

  const grab = (event: GestureResponderEvent) => {
    if (closeOpenRow !== close) closeOpenRow?.();
    touched.set(true);
    fingerFrom = event.pageX;
  };
  const follow = (event: GestureResponderEvent) => {
    const offset = rowFrom + event.pageX - fingerFrom;
    const next = armedSide(offset, width, { leading: props.leading !== undefined, trailing: props.trailing !== undefined });
    if (next === armed()) return;
    armed.set(next);
    if (next) Haptics.impact("medium");
  };
  const release = ({ cancelled, value, velocity }: PanEvent) => {
    const side = armed();
    armed.set(null);
    if (cancelled) {
      rest(open());
      return;
    }
    const action = side === "leading" ? props.leading : side === "trailing" ? props.trailing : undefined;
    rest(!action && props.trailing !== undefined && staysOpen(value?.x ?? 0, velocity.x), velocity.x);
    action?.onTrigger("swipe");
  };

  // 没有动作的一侧拉不动；右侧过了触发点后变沉。
  const shown = () =>
    x.interpolate({
      inputRange: [-2000, 0, REVEAL, REVEAL + 1000],
      outputRange: [props.trailing ? -2000 : 0, 0, props.leading ? REVEAL : 0, props.leading ? REVEAL + 300 : 0],
    });
  // 只有一侧有动作时，另一个方向的拖动留给外面（返回手势）。
  const direction = () => (open() || (props.leading && props.trailing) ? undefined : props.leading ? "right" : "left");

  return (
    <View
      class="overflow-hidden"
      onLayout={({ bounds }) => {
        width = bounds.size.width;
      }}
    >
      <If when={touched() ? props.leading : undefined}>
        {(action) => (
          <View
            class={`absolute inset-0 flex-row items-center gap-2 px-6 transition-colors duration-120 ease-out ${LOOKS[action().tone ?? "primary"][armed() === "leading" ? "armed" : "idle"]}`}
            style={{ opacity: x.interpolate({ inputRange: [0, 1], outputRange: [0, 1] }) }}
            accessibilityElementsHidden
          >
            <Icon name={action().icon} size={24} />
            <Text variant="meta" weight="strong" tone="inherit" lines={1}>
              {action().label}
            </Text>
          </View>
        )}
      </If>
      <If when={touched() ? props.trailing : undefined}>
        {(action) => (
          <View
            class={`absolute inset-0 flex-row justify-end ${LOOKS[action().tone ?? "primary"][armed() === "trailing" ? "armed" : "idle"]}`}
            style={{ opacity: x.interpolate({ inputRange: [-1, 0], outputRange: [1, 0] }) }}
            accessibilityElementsHidden={!open()}
          >
            <BaseButton
              onPress={() => {
                close();
                action().onTrigger("press");
              }}
              disabled={!open()}
              accessibilityLabel={action().label}
              class="items-center justify-center gap-1 px-2 active:opacity-70"
              style={{ width: REVEAL }}
            >
              <View class={`transition-transform duration-120 ease-out ${armed() === "trailing" ? "scale-125 motion-reduce:scale-100" : ""}`}>
                <Icon name={action().icon} size={24} />
              </View>
              <Text variant="caption" tone="inherit" lines={2} align="center">
                {action().label}
              </Text>
            </BaseButton>
          </View>
        )}
      </If>
      <View
        class={!enabled() ? "" : props.surface === "card" ? "bg-card" : "bg-background"}
        style={{ translate: [shown(), 0] }}
        pan={enabled() ? { x } : undefined}
        panActivation={enabled() ? { activeOffsetX: 10, failOffsetY: 10, direction: direction() } : undefined}
        onResponderGrant={enabled() ? grab : undefined}
        onResponderMove={enabled() ? follow : undefined}
        // 只要有一个拖动监听，系统就给这一行装上不分方向的手势，挡住外层滚动；停用时要全部撤掉。
        onPanStart={
          enabled()
            ? ({ value }) => {
                rowFrom = value?.x ?? 0;
              }
            : undefined
        }
        onPanEnd={enabled() ? release : undefined}
      >
        {props.children}
        {/* 露出动作时，点行内任何位置都只是收回。 */}
        <If when={open()}>
          <View class="absolute inset-0" onPress={close} accessibilityElementsHidden testID="swipe-row-close" />
        </If>
      </View>
    </View>
  );
}
