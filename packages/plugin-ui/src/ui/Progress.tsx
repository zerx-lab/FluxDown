import { Progress as BaseProgress } from "nsh/base";
import { theme } from "./theme";

/** `value` 为 0..1；`null` 表示进度未知。 */
export function Progress(props: { value: number | null; accessibilityLabel: string; testID?: string }) {
  const fraction = () => (props.value === null ? 0 : Math.min(1, Math.max(0, props.value)));
  return (
    <BaseProgress
      testID={props.testID}
      value={fraction() * 100}
      indeterminate={props.value === null}
      accessibilityLabel={props.accessibilityLabel}
      style={{ alignSelf: "stretch" }}
      trackStyle={{ height: 8, overflow: "hidden", borderRadius: 9999, backgroundColor: theme().color.progressTrack }}
      indicatorClass={props.value === null ? "w-2/5 animate-pulse motion-reduce:animate-none" : ""}
      indicatorStyle={{ height: 8, borderRadius: 9999, backgroundColor: theme().color.progressFill }}
    />
  );
}
