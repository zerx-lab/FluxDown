// 任务详情的头部：没走完的任务是进度，已完成的是三个数字。卡片底部是速度曲线；失败时先说原因，曲线移到「速度」一节。
import type { JSX } from "nsh";
import { computed, effect, untracked } from "nsh";
import { fmt, t } from "../../i18n";
import { isRecording, type DownloadTaskView } from "../../shared/downloads";
import type { TaskSpeedHistoryDto } from "../../shared/protocol";
import { offlineReason, type PageHost, taskNotes, usePageActive, usePageHost } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Stats, Text } from "../../ui";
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
import { startsAt } from "./rules";
import { LiveCurve, RecordCurve } from "./SpeedCurve";
import { recordStats } from "./useSpeed";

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

/** 状态一变，卡片换掉的内容带过渡，下面的跟着滑到新位置；同一状态里的数据刷新不动。 */
function useStateMotion(state: () => string | undefined): void {
  const active = usePageActive();
  let before = untracked(state);
  effect(() => {
    const now = state();
    if (now !== before && untracked(active)) animateNextUpdate();
    before = now;
  });
}

export function Hero(props: HeroProps): JSX.Element {
  const host = usePageHost();
  const view = () => host.data.taskView(props.taskId);
  const state = computed(() => view()?.state);
  useStateMotion(state);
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
    // 断线时按钮都不能用，写明是哪台主机、是不是正在重连，不只说「重新连接后可用」。
    const offline = offlineReason(host);
    if (offline !== null) return offline.title;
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
          status={isRecording(current()) ? t("liveRecording") : statusText(current())}
          tone={statusTone(current())}
          note={note()}
          bottom={
            <If
              when={state() === "downloading"}
              else={
                <If when={state() === "failed" ? null : props.record}>
                  {(record) => <RecordCurve record={record()} />}
                </If>
              }
            >
              <LiveCurve taskId={props.taskId} />
            </If>
          }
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
      stale={data.readonly()}
      amount={amountText(props.view, runtime())}
      etaSeconds={running() && !isRecording(props.view) && !data.readonly() ? props.view.etaSeconds : null}
      value={progress()}
      totalBytes={props.view.sizeBytes > 0 ? props.view.sizeBytes : undefined}
      segments={runtime()?.segments}
      // 还在取文件信息时没有进度可画，让它动起来，看得出没有卡住。
      state={props.view.preparing && progress() === null ? "running" : flowStateOf(props.view)}
      accessibilityLabel={t("appTaskProgressLabel", { name: props.view.name })}
    />
  );
}

