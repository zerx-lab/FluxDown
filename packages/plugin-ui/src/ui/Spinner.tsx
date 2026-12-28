import { View } from "nsh";
import { theme, withAlpha } from "./theme";

export function Spinner(props: { size?: number; color?: string; accessibilityLabel?: string; testID?: string }) {
  const color = () => props.color ?? theme().color.mutedForeground;
  return (
    <View
      testID={props.testID}
      role="progressbar"
      accessibilityLabel={props.accessibilityLabel}
      class="animate-spin"
      style={{
        width: props.size ?? 14,
        height: props.size ?? 14,
        flexShrink: 0,
        borderRadius: 9999,
        borderWidth: 2,
        borderColor: color(),
        borderTopColor: withAlpha(color(), 0.2),
      }}
    />
  );
}
