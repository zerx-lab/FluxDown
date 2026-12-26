// 选一个时刻的设置行，可以不设。点开面板选小时与分钟；iOS 用系统的时间选择器，就在行内改。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { Button } from "./Button";
import { Chip } from "./Chip";
import { hasSystemControl } from "./ios/controls";
import { SystemTimeRow } from "./ios/controlsTime";
import { Row } from "./Row";
import { Sheet } from "./Sheet";
import { uiStrings } from "./strings";
import { Text } from "./Text";
import { FIRST_TIME, formatTime, minuteChoices, pad } from "./time";

export interface TimeRowProps {
  title: string;
  /** 当日第几分钟；`null` 为没有设。 */
  minutes: number | null;
  onChange: (minutes: number | null) => void;
  /** 时刻要多说一句时的写法，如「次日 07:00」；缺省只写时刻。 */
  valueText?: string;
  readOnly?: boolean;
  testID?: string;
}

export function TimeRow(props: TimeRowProps): JSX.Element {
  if (hasSystemControl("time")) return <SystemTimeRow {...props} />;
  const picking = signal(false);
  return (
    <>
      <Row
        title={props.title}
        value={props.minutes === null ? uiStrings().timeUnset : (props.valueText ?? formatTime(props.minutes))}
        accessory="menu"
        readOnly={props.readOnly}
        onPress={() => picking.set(true)}
        testID={props.testID}
      />
      <TimeSheet
        open={picking()}
        title={props.title}
        minutes={props.minutes}
        onClose={() => picking.set(false)}
        onChange={(minutes) => props.onChange(minutes)}
      />
    </>
  );
}

const HOURS = Array.from({ length: 24 }, (_, hour) => hour);

interface TimeSheetProps {
  open: boolean;
  title: string;
  minutes: number | null;
  onClose: () => void;
  onChange: (minutes: number | null) => void;
}

/** 点小时、点分钟，按钮上写着将要设成的时间。 */
function TimeSheet(props: TimeSheetProps): JSX.Element {
  const time = signal(FIRST_TIME);
  effect(() => {
    if (props.open) time.set(untracked(() => props.minutes) ?? FIRST_TIME);
  });
  const finish = (minutes: number | null) => {
    props.onClose();
    if (minutes !== props.minutes) props.onChange(minutes);
  };

  return (
    <Sheet
      open={props.open}
      onClose={() => props.onClose()}
      title={props.title}
      footer={
        <View class="gap-2">
          <Button block label={uiStrings().setTime(formatTime(time()))} onPress={() => finish(time())} testID="time-set" />
          <If when={props.minutes !== null}>
            <Button block variant="ghost" label={uiStrings().timeUnset} onPress={() => finish(null)} testID="time-clear" />
          </If>
        </View>
      }
    >
      <Choices
        title={uiStrings().hour}
        id="hour"
        values={HOURS}
        selected={Math.floor(time() / 60)}
        onSelect={(hour) => time.update((current) => hour * 60 + (current % 60))}
      />
      <Choices
        title={uiStrings().minute}
        id="minute"
        values={minuteChoices(time())}
        selected={time() % 60}
        onSelect={(minute) => time.update((current) => current - (current % 60) + minute)}
      />
    </Sheet>
  );
}

function Choices(props: {
  title: string;
  id: string;
  values: readonly number[];
  selected: number;
  onSelect: (value: number) => void;
}): JSX.Element {
  return (
    <View class="gap-2">
      <Text variant="meta" tone="muted" header>
        {props.title}
      </Text>
      <View class="flex-row flex-wrap">
        <Each of={props.values} key={(value) => value}>
          {(value) => (
            <View class="w-1/6 items-center py-1.5">
              <Chip
                label={pad(value())}
                selected={value() === props.selected}
                onPress={() => props.onSelect(value())}
                testID={`${props.id}-${value()}`}
              />
            </View>
          )}
        </Each>
      </View>
    </View>
  );
}
