// iOS 浮动操作区里的按钮：玻璃胶囊。按压、高光与相邻玻璃的融合都由系统给出。
import { token, type ViewStyle } from "nsh";
import type { ButtonVariant } from "../Button";

export interface ButtonLook {
  /** 底色与文字色的类名；图标沿用文字色。 */
  classes: string;
  style?: ViewStyle;
  /** 要在最底下铺一块 `GlassBed`；iOS 的玻璃由 `style` 给，用不到。 */
  bed?: boolean;
}

/** 玻璃上的文字与图标颜色，两端相同。 */
export const GLASS_INK: Record<ButtonVariant, string> = {
  primary: "text-primary-foreground",
  tonal: "text-primary",
  secondary: "text-foreground",
  ghost: "text-foreground",
  destructive: "text-destructive-foreground",
};

/**
 * 浮在正文上的原色玻璃：系统的太薄，背后的字会和它的字叠在一起，用浮层底色加厚；
 * 加厚后系统画的亮边在白底上看不出来，加一层浅投影。
 * 读取主题，要在绑定里调用。`token` 给出 `#rrggbbaa`，这里换掉透明度。
 */
export const readableGlass = (glassEffect: "regular" | "regular interactive" = "regular"): ViewStyle => ({
  glassEffect,
  glassTintColor: `${token("raised").slice(0, 7)}cc`,
  // 不用描边：玻璃会盖住它。
  boxShadow: "0 6px 20px rgb(0 0 0 / 0.12)",
});

/** 主按钮与危险按钮给玻璃着色，其余用加厚的原色玻璃；停用时不着色，也不响应触摸。读取主题，要在绑定里调用。 */
export function glassLook(variant: ButtonVariant, disabled: boolean): ButtonLook {
  if (disabled) return { classes: "text-muted-foreground/60", style: readableGlass() };
  const style: ViewStyle =
    variant === "primary" || variant === "destructive"
      ? { glassEffect: "regular interactive", glassTintColor: token(variant) }
      : readableGlass("regular interactive");
  return { classes: GLASS_INK[variant], style };
}
