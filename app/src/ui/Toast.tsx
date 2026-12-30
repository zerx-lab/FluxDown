// 短提示的展示件：排队与计时由外层负责，这里只管进出场、下划关闭与播报。
import type { JSX } from "nsh";
import { announce, createAnimatedValue, effect, platform, safeArea, signal, untracked, View } from "nsh";
import { duration, ease, settle } from "../theme";
import { Button } from "./Button";
import { isLargeText } from "./env";
import { FloatingGlassBed, isTranslucent } from "./glass";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { EDGE } from "./ios/TabDockFrame";
import { readableGlass } from "./ios/controlsButton";
import { hairline } from "./marks";
import { Text, type TextTone } from "./Text";

export interface ToastContent {
  id: string | number;
  text: string;
  tone?: "neutral" | "success" | "warning" | "error";
  /** 最多一个动作，如「撤销」「打开」。 */
  action?: { label: string; onPress: () => void };
}

export interface ToastProps {
  /** 当前要显示的一条；null 收起。 */
  toast: ToastContent | null;
  /** 用户划走，或按了动作。 */
  onDismiss: () => void;
  /** 到屏幕底边的距离，有底部栏时传 `dockInset()`。 */
  bottomInset?: number;
}

const MARKS: Record<"success" | "warning" | "error", { icon: IconName; tone: TextTone }> = {
  success: { icon: "circle-check", tone: "success" },
  warning: { icon: "triangle-alert", tone: "warning" },
  error: { icon: "circle-alert", tone: "destructive" },
};

/** 划过这个距离（点）或速度（点 / 秒）即关闭。 */
const DISMISS_DISTANCE = 24;
const DISMISS_VELOCITY = 400;
const RISE = 16;

/** iOS 是系统玻璃：圆角是一行时高度的一半，一行正好是胶囊，多行是圆角矩形。 */
const isGlass = platform.os === "ios";
const SURFACE = isGlass ? "rounded-[24px] pl-5 pr-3" : "rounded-control border-border pl-4 pr-2 shadow-glass";
/** 左右留白：iOS 与标签栏的胶囊对齐。 */
const SIDE = isGlass ? EDGE : 16;

/** 绝对定位在父容器底部，不挡它周围的点按。 */
export function Toast(props: ToastProps): JSX.Element {
  // 收起时内容要留到动画结束。
  const shown = signal<ToastContent | null>(null);
  const presence = createAnimatedValue(0);
  const drag = createAnimatedValue(0);

  const leave = async () => {
    const finished = await ease(presence, 0, duration.fast);
    if (finished && untracked(() => props.toast) === null) shown.set(null);
  };

  effect(() => {
    const next = props.toast;
    untracked(() => {
      if (!next) {
        if (shown()) void leave();
        return;
      }
      if (shown()?.id !== next.id) {
        drag.set(0);
        announce(next.text);
      }
      shown.set(next);
      void ease(presence, 1, duration.base);
    });
  });

  return (
    <If when={shown()}>
      {(toast) => (
        <View
          class="absolute left-0 right-0 flex-row justify-center"
          style={{ bottom: props.bottomInset ?? safeArea().bottom + 16, paddingHorizontal: SIDE, pointerEvents: "box-none" }}
        >
          <View
            class={`min-h-12 min-w-0 max-w-120 shrink flex-row flex-wrap items-center justify-end gap-x-3 py-2 ${SURFACE} ${toast().action ? "w-full" : ""}`}
            panActivation={{ direction: "down", activeOffsetY: 6, failOffsetX: 16 }}
            pan={{ y: drag }}
            onPanEnd={({ translation, velocity, cancelled }) => {
              if (!cancelled && (translation.y > DISMISS_DISTANCE || velocity.y > DISMISS_VELOCITY)) props.onDismiss();
              else void settle(drag, 0, velocity.y);
            }}
            style={{
              ...(isGlass ? readableGlass() : { borderWidth: isTranslucent ? 0 : hairline() }),
              opacity: presence,
              translate: [0, presence.interpolate({ inputRange: [0, 1], outputRange: [RISE, 0] }).add(drag)],
            }}
          >
            <If when={!isGlass}>
              <FloatingGlassBed class="rounded-control" />
            </If>
            {/* 与动作在一行放不下时，动作换到下一行，不挤压文字。 */}
            <View
              class={`min-w-0 shrink grow flex-row items-center gap-3 py-1.5 pr-2 ${toast().action ? (isLargeText() ? "basis-full" : "basis-40") : ""}`}
            >
              <If when={toast().tone !== undefined && toast().tone !== "neutral" ? MARKS[toast().tone as keyof typeof MARKS] : undefined}>
                {(mark) => <Icon name={mark().icon} size={20} tone={mark().tone} />}
              </If>
              <Text variant="meta" weight="medium" lines={3} class="min-w-0 shrink">
                {toast().text}
              </Text>
            </View>
            <If when={toast().action}>
              {(action) => (
                <Button
                  variant="ghost"
                  size="sm"
                  label={action().label}
                  onPress={() => {
                    // 动作可能接着提示别的事，先收起这一条。
                    const { onPress } = action();
                    props.onDismiss();
                    onPress();
                  }}
                />
              )}
            </If>
          </View>
        </View>
      )}
    </If>
  );
}
