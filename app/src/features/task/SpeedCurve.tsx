// 速度曲线与上面的一句话。左右拖动时，那句话换成手指所在时刻的速度。
import type { JSX } from "nsh";
import { computed, signal, View } from "nsh";
import { fmt, t } from "../../i18n";
import { type TaskSpeedHistoryDto, TASK_STATUS } from "../../shared/protocol";
import { usePageHost } from "../../shell";
import { type ScrubPoint, SpeedStrip, type SpeedStripProps, Text } from "../../ui";
import { downloadLimitOf } from "./rules";
import { recordCurve, useLiveSpeed } from "./useSpeed";

interface CurveProps extends Pick<SpeedStripProps, "samples" | "tone" | "limit"> {
  /** 平时的一句话。 */
  caption: string;
  /** 读屏的一句话，要带最高速度。 */
  label: string;
  read: (point: ScrubPoint) => string;
}

function Curve(props: CurveProps): JSX.Element {
  const point = signal<ScrubPoint | null>(null);
  const reading = () => {
    const at = point();
    return at === null ? null : props.read(at);
  };
  return (
    <View class="gap-1 self-stretch">
      <View class="px-4" accessibilityElementsHidden>
        {/* 固定一行：拖动时两句话长短不同，曲线不能跟着上下动。 */}
        <Text variant="caption" tone={reading() === null ? "muted" : "default"} numeric lines={1} fit={0.7} testID="task-curve-caption">
          {reading() ?? props.caption}
        </Text>
      </View>
      <SpeedStrip
        samples={props.samples}
        tone={props.tone}
        limit={props.limit}
        accessibilityLabel={props.label}
        onScrub={(at) => point.set(at)}
        testID="task-curve"
      />
    </View>
  );
}

/** 下载中：最近一分钟，每秒一个采样。 */
export function LiveCurve(props: { taskId: string }): JSX.Element {
  const { data } = usePageHost();
  const dto = () => data.task(props.taskId);
  const live = useLiveSpeed(
    () => props.taskId,
    () => dto()?.status === TASK_STATUS.downloading,
  );
  const limit = computed(() => {
    const task = dto();
    return task === undefined ? null : downloadLimitOf(task) || null;
  });
  const label = () => t("appTaskSpeedLabel", { peak: fmt.speed(Math.max(0, ...live())) });
  return (
    <Curve
      samples={live()}
      limit={limit()}
      caption={label()}
      label={label()}
      read={({ back, speed }) =>
        back === 0 ? t("appTaskCurveNow", { speed: fmt.speed(speed) }) : t("appTaskCurveAgo", { time: fmt.duration(back), speed: fmt.speed(speed) })
      }
    />
  );
}

export interface RecordCurveProps {
  record: TaskSpeedHistoryDto;
  /** 旁边已经写了峰值，不再重复。 */
  plain?: boolean;
}

/** 停下之后：整个下载过程。太短的没有起伏可看，不画。 */
export function RecordCurve(props: RecordCurveProps): JSX.Element {
  const samples = computed(() => recordCurve(props.record));
  const label = () => t("appTaskCurveLabel", { peak: fmt.speed(props.record.peakBps) });
  const seconds = ({ back, count }: ScrubPoint) =>
    ((count - 1 - back) / Math.max(1, count - 1)) * props.record.samples.length * Math.max(1, props.record.bucketSecs);
  return (
    <If when={samples().length > 1}>
      <Curve
        samples={samples()}
        tone="muted"
        caption={props.plain ? t("mobileSpeedCurve") : label()}
        label={label()}
        read={(point) => t("appTaskCurveAt", { time: fmt.duration(seconds(point)), speed: fmt.speed(point.speed) })}
      />
    </If>
  );
}
