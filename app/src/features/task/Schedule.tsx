// 计划开始时间：给出几个常用时刻，选中立即生效。到点之前任务不会自己开始。
import type { JSX } from "nsh";
import { computed, signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { fmt, t } from "../../i18n";
import { usePageHost } from "../../shell";
import { type SelectOption, SelectSheet } from "../../ui";
import { useSaving } from "./editing";
import { FieldRow } from "./fields";
import { nextAt, startsAt, upcoming } from "./rules";
import { type TaskFacts, useTaskScope } from "./scope";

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

/** 手机的引擎随应用停下，系统也不会为计划唤起它；其他主机一直在运行，不用说明。 */
const punctuality = (hostId: string): string | undefined => (hostId === LOCAL_HOST_ID ? t("appTaskStartPhoneHint") : undefined);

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
      description={punctuality(props.hostId)}
      options={options()}
      selected={String(upcoming(props.value))}
      onSelect={(key) => {
        if (Number(key) !== props.value) props.onSelect(Number(key));
      }}
      testID="task-schedule-sheet"
    />
  );
}

export function ScheduleRow(props: { facts: TaskFacts }): JSX.Element {
  const { hostId } = usePageHost();
  const { editable } = useTaskScope();
  const choosing = signal(false);
  const saving = useSaving({ taskId: () => props.facts.taskId, what: "taskEditScheduledAt" });
  const planned = () => startsAt(props.facts.properties);
  const editableNow = () => editable.snapshot()?.capabilities.schedule === true;
  return (
    <If when={editableNow() || planned() > 0}>
      <FieldRow
        title={t("taskEditScheduledAt")}
        value={planned() > 0 ? fmt.dateTime(planned()) : t("queueScheduleTimeUnset")}
        description={planned() > 0 ? punctuality(hostId) : undefined}
        onEdit={editableNow() ? () => choosing.set(true) : undefined}
        busy={saving.busy()}
        error={saving.failure()?.reason ?? null}
        testID="task-schedule"
      />
      <ScheduleSheet
        open={choosing()}
        hostId={hostId}
        value={planned()}
        onSelect={(at) => void saving.run(() => editable.save({ scheduledAt: at }, null))}
        onClose={() => choosing.set(false)}
      />
    </If>
  );
}
