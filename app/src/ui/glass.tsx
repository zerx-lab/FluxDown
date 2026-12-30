// Android 自绘浮层与浮动按钮的玻璃。iOS 用系统玻璃，不用它。
import type { JSX } from "nsh";
import { cleanup, colorScheme, computed, platform, signal, token, View } from "nsh";
import type { ButtonVariant } from "./Button";
import { type ButtonLook, GLASS_INK } from "./ios/controlsButton";

const api = platform.os === "android" ? Number.parseFloat(platform.version) : 0;

/** 13 起有带折射边缘的玻璃材质，12 只有背景模糊，更旧的两样都没有。 */
const MATERIAL = api >= 33 ? "glass" : api >= 31 ? "blur" : "solid";

/** 浮层铺了玻璃，边缘由材质画出；否则是 `raised` 实底。 */
export const isTranslucent = MATERIAL !== "solid";

/**
 * 底部栏上浮起的透镜。它自己不是玻璃：再叠一块玻璃，拖动的每一帧都要把整条栏重新取样、模糊，观感却几乎没有差别。
 * 没有玻璃材质时是实底，靠投影与栏分开。
 */
export const LENS = MATERIAL === "solid" ? "bg-raised" : "border border-raised bg-raised/85 dark:border-foreground/20 dark:bg-foreground/20";

/** Android 的 `regular` 总往白色混，深色下把底色冲成亮灰，改用 `clear`；iOS 的 `regular` 自己会适应深色。 */
export const adaptiveGlass = (): "regular" | "clear" => (platform.os === "android" && colorScheme() === "dark" ? "clear" : "regular");

/**
 * 浮动操作区里的按钮。主按钮与危险按钮给材质着色，没有材质的系统是实底；其余与停用的铺 `GlassBed`。
 * 深色下给材质着色会发暗，改为在 `clear` 上铺接近不透明的强调色。
 * 读取主题，要在绑定里调用。
 */
export function drawnGlassLook(variant: ButtonVariant, disabled: boolean): ButtonLook {
  if (disabled) return { classes: "text-muted-foreground/60 shadow-glass", bed: true };
  const ink = `${GLASS_INK[variant]} shadow-glass`;
  if (variant !== "primary" && variant !== "destructive") return { classes: ink, bed: true };
  if (MATERIAL !== "glass") return { classes: `${ink} ${variant === "primary" ? "bg-primary" : "bg-destructive"}` };
  if (adaptiveGlass() === "regular") return { classes: ink, style: { glassEffect: "regular", glassTintColor: token(variant) } };
  return { classes: `${ink} ${variant === "primary" ? "bg-primary/90" : "bg-destructive/90"}`, style: { glassEffect: "clear" } };
}

const floating = signal(0);

/** 有没有玻璃浮在页面内容上（菜单、提示条），包括进出场期间。自带绘制的原生内容要据此配合取样。 */
export const glassFloating = computed(() => floating() > 0);

/** 浮在页面内容上的 `GlassBed`：菜单与提示条用它。 */
export function FloatingGlassBed(props: { class: string }): JSX.Element {
  if (isTranslucent) {
    floating.update((count) => count + 1);
    cleanup(() => floating.update((count) => count - 1));
  }
  return <GlassBed class={props.class} />;
}

/**
 * 铺在浮层最底下的一层，作为它的第一个子视图；圆角由 `class` 给，与浮层相同。浮层自己只留圆角与投影，不设底色：弹出菜单会裁掉子视图的投影。
 *
 * `regular` 玻璃总往白色混，只适合浅色。深色先模糊再压暗，上面叠不混白的 `clear`，颜色透得出来，边缘仍有折射与亮线。
 */
export function GlassBed(props: { class: string }): JSX.Element {
  const layer = () => `absolute inset-0 ${props.class}`;
  if (MATERIAL === "solid") return <View class={`${layer()} bg-raised`} style={{ pointerEvents: "none" }} />;
  if (MATERIAL === "blur") {
    return <View class={`${layer()} border border-border bg-raised/75 backdrop-blur-[20px]`} style={{ pointerEvents: "none" }} />;
  }
  return (
    <View class={layer()} style={{ pointerEvents: "none" }}>
      <View class={`${layer()} dark:bg-raised/60 dark:backdrop-blur-[16px]`} />
      <View class={`${layer()} glass bg-raised/20 dark:glass-clear dark:bg-raised/25`} />
      {/* 材质在左右两端画的边偏黑，盖一圈均匀的亮边；外面的细线在 `shadow-glass` 里。 */}
      <View class={`${layer()} border border-raised/80 dark:border-foreground/10`} />
    </View>
  );
}
