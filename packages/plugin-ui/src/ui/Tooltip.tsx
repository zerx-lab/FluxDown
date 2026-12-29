import type { JSX } from "nsh";
import { Text } from "nsh";
import { Tooltip as BaseTooltip } from "nsh/base";
import { theme } from "./theme";

/** 用作任意元素的 `tooltip` 属性：`<View tooltip={tooltip(text)}>`。触屏上不显示，只放看不到也不影响操作的补充说明。 */
export function tooltip(text: string): JSX.Element {
  return (
    <BaseTooltip
      style={{
        maxWidth: 320,
        paddingLeft: theme().space.sm,
        paddingRight: theme().space.sm,
        paddingTop: theme().space.xs,
        paddingBottom: theme().space.xs,
        borderWidth: 1,
        borderColor: theme().color.border,
        borderRadius: theme().radius.md,
        backgroundColor: theme().color.surface,
        boxShadow: "0 4px 12px #00000033",
      }}
    >
      <Text style={{ ...theme().text.xs, color: theme().color.surfaceForeground }}>{text}</Text>
    </BaseTooltip>
  );
}
