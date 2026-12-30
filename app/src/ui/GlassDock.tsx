// Android 手机的悬浮底部栏，交互与 iOS 26 的系统标签栏一致：按下时选中底块浮起成一片透镜，跟着手指滑，松手落到最近的一项。
// 手势与位置在 `lens.ts`。
import type { AnimatedNode, JSX } from "nsh";
import { computed, safeArea, View } from "nsh";
import { Tab, Tabs } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { DOCK_HEIGHT, DOCK_MARGIN, dockOffset, keyboardHeight } from "./env";
import { GlassBed, LENS } from "./glass";
import { Icon } from "./Icon";
import { createLens } from "./lens";
import { type DockProps, navItemName } from "./navItem";
import { NavBadge, NewButton } from "./navParts";
import { ProgressLine } from "./progress";
import { Text } from "./Text";

/** 透镜静止时与选中底块同高，浮起后超出栏的上下边。 */
const LENS_HEIGHT = DOCK_HEIGHT - 8;
const LENS_GROWTH = 0.3;
/** 透镜四周给投影留的地方：淡入淡出时，系统把半透明的一层裁到自身边界。 */
const SHADOW_ROOM = 32;
/** 透镜下的图标与文字放大多少。 */
const FACE_GROWTH = 0.12;
/** 总进度细线的宽度。 */
const PROGRESS_WIDTH = 32;

export function GlassDock(props: DockProps): JSX.Element {
  const hidden = () => props.visible === false || props.pushed === true || keyboardHeight() > 0;
  const lens = createLens({
    keys: () => props.items.map(({ key }) => key),
    selected: () => props.selected,
    onSelect: (key) => props.onSelect(key),
    hops: true,
  });
  return (
    <View
      class={`absolute bottom-0 left-0 right-0 items-center transition duration-200 ease-out ${hidden() ? "translate-y-full opacity-0 motion-reduce:translate-y-0" : ""}`}
      style={{
        paddingBottom: dockOffset(),
        paddingLeft: Math.max(DOCK_MARGIN, safeArea().left),
        paddingRight: Math.max(DOCK_MARGIN, safeArea().right),
        pointerEvents: hidden() ? "none" : "box-none",
      }}
      accessibilityElementsHidden={hidden()}
      testID="dock"
    >
      <View
        class="w-full max-w-120 flex-row items-center gap-2"
        style={{ pointerEvents: "box-none" }}
        onLayout={({ bounds }) => lens.placeBar(bounds.origin.x)}
      >
        <View
          class="min-w-0 flex-1 rounded-full shadow-glass"
          style={{ height: DOCK_HEIGHT, scale: lens.raised.mul(0.015).add(1) }}
          panActivation={{ activeOffsetX: 4, activeOffsetY: 12 }}
          pan={{ x: lens.finger }}
          onTouchStart={lens.press}
          onTouchEnd={lens.lift}
          onTouchCancel={lens.lift}
          onPanStart={lens.startDrag}
          onResponderMove={lens.drag}
          onPanEnd={lens.endDrag}
        >
          <GlassBed class="rounded-full" />
          {/* 只在动的时候存在。 */}
          <If when={lens.shown()}>
            <View
              class="absolute left-0"
              style={{
                top: (DOCK_HEIGHT - LENS_HEIGHT) / 2 - SHADOW_ROOM,
                padding: SHADOW_ROOM,
                opacity: lens.raised,
                translate: [lens.center.sub(lens.width() / 2 + SHADOW_ROOM), 0],
                scale: [
                  lens.raised.mul(LENS_GROWTH).add(1).add(lens.stretch),
                  lens.raised.mul(LENS_GROWTH).add(1).sub(lens.stretch.mul(0.6)),
                ],
                pointerEvents: "none",
              }}
              accessibilityElementsHidden
              testID="dock-lens"
            >
              <View class={`rounded-full shadow-float ${LENS}`} style={{ width: lens.width(), height: LENS_HEIGHT }} />
            </View>
          </If>
          <Tabs orientation="horizontal" accessibilityLabel={props.accessibilityLabel} class="flex-1 flex-row p-1">
            <Each of={props.items} key={(item) => item.key}>
              {(item) => {
                const near = computed(() => lens.nearness(item().key));
                return (
                  // 按文字长短分配宽度，德文等长标签不挤在四等分里。
                  <Tab
                    selected={item().key === props.selected}
                    onPress={() => {
                      if (item().key !== props.selected) Haptics.selection();
                      props.onSelect(item().key);
                    }}
                    accessibilityLabel={navItemName(item())}
                    onLayout={({ bounds }) =>
                      lens.placeItem(item().key, { center: bounds.origin.x + bounds.size.width / 2, width: bounds.size.width })
                    }
                    class="min-w-12 flex-auto"
                  >
                    <View
                      class="absolute inset-0 rounded-full bg-foreground/8 dark:bg-foreground/12"
                      style={{ opacity: near().mul(lens.settled) }}
                    />
                    <View
                      class="flex-1 items-center justify-center gap-0.5 px-1"
                      style={{ scale: near().mul(lens.raised).mul(FACE_GROWTH).add(1) }}
                    >
                      <View>
                        <Tinted amount={near()}>{() => <Icon name={item().icon} size={22} />}</Tinted>
                        <NavBadge item={item()} variant="tab" />
                      </View>
                      <View class="self-stretch">
                        <Tinted amount={near()}>
                          {() => (
                            <Text variant="tab" tone="inherit" lines={1} fit={0.8} maxScale={1.2} align="center">
                              {item().label}
                            </Text>
                          )}
                        </Tinted>
                      </View>
                    </View>
                  </Tab>
                );
              }}
            </Each>
          </Tabs>
          <If when={props.progress}>
            {(progress) => (
              <View
                class="absolute bottom-1"
                style={{ left: (lens.centerOf(progress().key) ?? 0) - PROGRESS_WIDTH / 2, width: PROGRESS_WIDTH, pointerEvents: "none" }}
              >
                <ProgressLine value={progress().value} accessibilityLabel={progress().label} height={2} />
              </View>
            )}
          </If>
        </View>
        <NewButton nav={props} />
      </View>
    </View>
  );
}

/** 随透镜远近在正文色与强调色之间过渡：图标的颜色不能直接绑动画值，所以叠两份，此消彼长。 */
function Tinted(props: { amount: AnimatedNode; children: () => JSX.Element }): JSX.Element {
  return (
    <>
      <View class="text-foreground" style={{ opacity: props.amount.mul(-1).add(1) }}>
        {props.children()}
      </View>
      <View class="absolute inset-0 text-primary" style={{ opacity: props.amount }} accessibilityElementsHidden>
        {props.children()}
      </View>
    </>
  );
}
