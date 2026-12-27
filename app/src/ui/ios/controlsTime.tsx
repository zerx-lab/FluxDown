// 选时刻的行（iOS）：开关决定设不设，打开后旁边出现系统的时间选择器。
import type { JSX } from "nsh";
import { View } from "nsh";
import { Row } from "../Row";
import { uiStrings } from "../strings";
import type { TimeRowProps } from "../TimeRow";
import { FIRST_TIME, formatTime } from "../time";
import { Switch } from "../toggles";
import { SystemTime } from "./controls";

export function SystemTimeRow(props: TimeRowProps): JSX.Element {
  /** 关掉再打开，回到刚才的时刻。 */
  let last = FIRST_TIME;
  const turn = (on: boolean) => {
    last = props.minutes ?? last;
    props.onChange(on ? last : null);
  };
  /** 改不了时和其他行一样只写文字。 */
  const value = () => {
    if (props.minutes === null) return uiStrings().timeUnset;
    return props.readOnly ? formatTime(props.minutes) : undefined;
  };
  /** 选择器只写时刻，要多说的一句放在标题下面。 */
  const note = () => (props.minutes === null || props.valueText === formatTime(props.minutes) ? undefined : props.valueText);
  return (
    <Row
      title={props.title}
      value={value()}
      description={note()}
      readOnly={props.readOnly}
      trailing={
        <View class="flex-row items-center gap-3">
          <If when={props.minutes !== null && !props.readOnly}>
            <SystemTime
              minutes={props.minutes ?? last}
              onChange={(minutes) => props.onChange(minutes)}
              accessibilityLabel={props.title}
              testID={props.testID && `${props.testID}-time`}
            />
          </If>
          <Switch
            checked={props.minutes !== null}
            onChange={turn}
            disabled={props.readOnly}
            accessibilityLabel={props.title}
            testID={props.testID && `${props.testID}-switch`}
          />
        </View>
      }
      testID={props.testID}
    />
  );
}
