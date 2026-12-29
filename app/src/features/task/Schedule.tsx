// 计划开始时间：给出几个常用时刻，选中立即生效。到点之前任务不会自己开始。
import type { JSX } from "nsh";
import { computed, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { fmt, t } from "../../i18n";
import { type SelectOption, SelectSheet } from "../../ui";
import { nextAt, upcoming } from "./rules";

const MORNING = 7;
const NIGHT = 23;
const HOUR_SECS = 3600;

function choices(planned: number): readonly SelectOption[] {
  const now = new Date();
  const soon = Math.floor(now.getTime() / 1000) + HOUR_SECS;
  const times = [MORNING, NIGHT]
    .map((hour) => nextAt(now, hour))
    .sort((left, right) => left.getTime() - right.getTime())
    .map((at) => ({
      key: String(at.getTime() / 1000),
      label: t(at.getDate() === now.getDate() ? "appTaskStartToday" : "appTaskStartTomorrow", {
        time: `${String(at.getHours()).padStart(2, "0")}:00`,
      }),
    }));
  const own = planned > 0 && times.every(({ key }) => key !== String(planned));
  return [
    { key: "0", label: t("queueScheduleTimeUnset") },
    ...(own ? [{ key: String(planned), label: fmt.dateTime(planned) }] : []),
    { key: String(soon), label: t("appTaskStartInHour"), detail: fmt.dateTime(soon) },
    ...times,
  ];
}

export interface ScheduleSheetProps {
  open: boolean;
  /** 任务所在的主机。 */
  hostId: string;
  /** Unix 秒，0 为不定时。 */
  value: number;
  /** 选了别的时刻，写法同 `value`；面板随后请求关闭。 */
  onSelect: (at: number) => void;
  onClose: () => void;
}

/** 选计划开始时间。不依赖任务详情，新建下载也用它。 */
export function ScheduleSheet(props: ScheduleSheetProps): JSX.Element {
  // 只在打开时算一次：选中后收起的途中，选项不跟着变。
  const options = computed<readonly SelectOption[]>((shown) =>
    props.open ? choices(untracked(() => upcoming(props.value))) : (shown ?? []),
  );
  return (
    <SelectSheet
      open={props.open}
      onClose={() => props.onClose()}
      title={t("taskEditScheduledAt")}
      // 手机的引擎随应用停下，系统也不会为计划唤起它；其他主机一直在运行，不用说明。
      description={props.hostId === LOCAL_HOST_ID ? t("appTaskStartPhoneHint") : undefined}
      options={options()}
      selected={String(upcoming(props.value))}
      onSelect={(key) => {
        if (Number(key) !== props.value) props.onSelect(Number(key));
      }}
      testID="task-schedule-sheet"
    />
  );
}
