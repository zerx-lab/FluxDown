// 任务详情的头部：没走完的任务是进度，已完成的是三个数字。卡片底部总是速度曲线，暂停前后高度不变。
import type { JSX } from "nsh";
import { computed, View } from "nsh";
import { fmt, t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import type { TaskSpeedHistoryDto } from "../../shared/protocol";
import { type PageHost, taskNotes, usePageHost } from "../../shell";
import { SpeedStrip, Stats, Text } from "../../ui";
import { blockedReason } from "./ActionBar";
import { HeroCard, ProgressBlock } from "./HeroCard";
import {
  amountText,
  flowStateOf,
  hasProgress,
  heroMetric,
  inProgress,
  progressOf,
  stateNotes,
  statusText,
  statusTone,
  tileBadge,
} from "./model";
import { downloadLimitOf, startsAt } from "./rules";
import { recordStats, useLiveSpeed, wholeCurve } from "./useSpeed";

export interface HeroProps {
  taskId: string;
  /** 整个下载过程的速度记录；没有时为 null。 */
  record: TaskSpeedHistoryDto | null;
}

/** 排在它前面的任务数；不在排队时为 null。 */
function queueAhead({ data }: PageHost, view: DownloadTaskView): number | null {
  if (view.state !== "pending" || view.preparing) return null;
  const position = data.daemonField("queuePositions")?.find((item) => item.taskId === view.taskId)?.position ?? 0;
  return position > 0 ? position - 1 : null;
}

export function Hero(props: HeroProps): JSX.Element {
  const host = usePageHost();
  const view = () => host.data.taskView(props.taskId);
  const note = computed(() => {
    const current = view();
    const dto = host.data.task(props.taskId);
    if (current === undefined || dto === undefined) return "";
    // 有计划的任务看起来只是停着，写明它什么时候开始。
    const planned = inProgress(current) && current.state !== "downloading" ? startsAt(dto.properties) : 0;
    return [
      ...stateNotes(current, queueAhead(host, current)),
      ...(planned > 0 ? [t("appTaskStartsAt", { time: fmt.dateTime(planned) })] : []),
      ...taskNotes(dto),
    ].join(" · ");
  });
  const blocked = computed(() => {
    const dto = host.data.task(props.taskId);
    return dto === undefined ? null : blockedReason(dto);
  });
  return (
    <If when={view()}>
      {(current) => (
        <HeroCard
          name={current().name || t("appTaskNamePending")}
          kind={current().kind}
          badge={tileBadge(current())}
          status={statusText(current())}
          tone={statusTone(current())}
          note={note()}
          bottom={<Curve taskId={props.taskId} record={props.record} />}
          testID="task"
        >
          <If when={hasProgress(current(), host.data.taskRuntime(props.taskId))}>
            <Progress view={current()} />
          </If>
          <If when={inProgress(current()) ? null : props.record}>{(record) => <Stats items={recordStats(record())} />}</If>
          <If when={blocked()}>
            {(reason) => (
              <Text variant="meta" tone="muted">
                {reason()}
              </Text>
            )}
          </If>
        </HeroCard>
      )}
    </If>
  );
}

function Progress(props: { view: DownloadTaskView }): JSX.Element {
  const { data } = usePageHost();
  const runtime = () => data.taskRuntime(props.view.taskId);
  const running = () => props.view.state === "downloading";
  const progress = () => progressOf(props.view, runtime());
  return (
    <ProgressBlock
      id={props.view.taskId}
      metric={heroMetric(props.view, runtime())}
      speed={running() ? (props.view.speed ?? 0) : null}
      amount={amountText(props.view, runtime())}
      etaSeconds={running() ? props.view.etaSeconds : null}
      value={progress()}
      totalBytes={props.view.sizeBytes > 0 ? props.view.sizeBytes : undefined}
      segments={runtime()?.segments}
      // 还在取文件信息时没有进度可画，让它动起来，看得出没有卡住。
      state={props.view.preparing && progress() === null ? "running" : flowStateOf(props.view)}
      accessibilityLabel={t("appTaskProgressLabel", { name: props.view.name })}
    />
  );
}

/** 下载中是最近一分钟，停下后是整个下载过程；已完成时峰值写在上面的数字里，不再配文字。 */
function Curve(props: HeroProps): JSX.Element {
  const { data } = usePageHost();
  const state = computed(() => data.taskView(props.taskId)?.state);
  const running = () => state() === "downloading";
  const live = useLiveSpeed(() => props.taskId, running);
  const whole = computed(() => wholeCurve(props.record?.samples ?? []));
  const limit = () => {
    const dto = data.task(props.taskId);
    return running() && dto !== undefined ? downloadLimitOf(dto) || null : null;
  };
  const label = () =>
    running()
      ? t("appTaskSpeedLabel", { peak: fmt.speed(Math.max(0, ...live())) })
      : t("appTaskCurveLabel", { peak: fmt.speed(props.record?.peakBps ?? 0) });
  return (
    <If when={running() || whole().length > 1}>
      <View class="gap-1 self-stretch">
        <If when={state() !== "completed"}>
          <View class="px-4" accessibilityElementsHidden>
            <Text variant="caption" tone="muted" numeric>
              {label()}
            </Text>
          </View>
        </If>
        <SpeedStrip samples={running() ? live() : whole()} tone={running() ? "primary" : "muted"} limit={limit()} accessibilityLabel={label()} />
      </View>
    </If>
  );
}
