// iOS 浮动操作区里的按钮：玻璃胶囊。按压、高光与相邻玻璃的融合都由系统给出，不另铺底色、描边或阴影。
import { token, type ViewStyle } from "nsh";
import type { ButtonVariant } from "../Button";

export interface ButtonLook {
  /** 底色与文字色的类名；图标沿用文字色。 */
  classes: string;
  style?: ViewStyle;
}

const INK: Record<ButtonVariant, string> = {
  primary: "text-primary-foreground",
  tonal: "text-primary",
  secondary: "text-foreground",
  ghost: "text-foreground",
  destructive: "text-destructive-foreground",
};

/** 主按钮与危险按钮给玻璃着色，其余用原色玻璃；停用时不着色，也不响应触摸。读取主题，要在绑定里调用。 */
export function glassLook(variant: ButtonVariant, disabled: boolean): ButtonLook {
  if (disabled) return { classes: "text-muted-foreground/60", style: { glassEffect: "regular" } };
  const tint = variant === "primary" || variant === "destructive" ? token(variant) : undefined;
  return { classes: INK[variant], style: { glassEffect: "regular interactive", glassTintColor: tint } };
}
