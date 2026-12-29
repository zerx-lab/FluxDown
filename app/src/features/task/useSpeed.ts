// 速度曲线的数据。实时曲线每秒取一次当前速度，打开页面时用主机保存的记录补上前一分钟。
import type { Accessor } from "nsh";
import { effect, signal, untracked } from "nsh";
import { fmt, t } from "../../i18n";
import type { TaskSpeedHistoryDto } from "../../shared/protocol";
import { type PageHost, usePageActive, usePageHost } from "../../shell";
import type { Stat } from "../../ui";

/** 与 `SpeedStrip` 的窗口一致；多一个，左移时不露出缺口。 */
const WINDOW = 61;
const SAMPLE_MS = 1000;

type History = Pick<TaskSpeedHistoryDto, "bucketSecs" | "samples">;

/** 全程记录的最后一分钟，展开成每秒一个。 */
export function lastMinute(history: History): number[] {
  const width = Math.max(1, history.bucketSecs);
  const tail = history.samples.slice(-Math.ceil(WINDOW / width));
  return tail.flatMap((speed) => Array.from({ length: width }, () => speed)).slice(-WINDOW);
}

/** 全程记录压到一屏能画下的点数；每格取平均，不丢总量。 */
export function wholeCurve(samples: readonly number[]): number[] {
  const count = WINDOW - 1;
  if (samples.length <= count) return stretch(samples, count);
  return Array.from({ length: count }, (_, index) => {
    const from = Math.floor((index * samples.length) / count);
    const to = Math.max(from + 1, Math.floor(((index + 1) * samples.length) / count));
    let sum = 0;
    for (let at = from; at < to; at += 1) sum += samples[at] ?? 0;
    return sum / (to - from);
  });
}

/** 比这还短的下载只有一段爬升，画出来看不出什么。 */
const CURVE_FROM_SECS = 10;

/** 停下之后要画的全程曲线；太短时为空。 */
export const recordCurve = ({ activeSecs, samples }: Pick<TaskSpeedHistoryDto, "activeSecs" | "samples">): number[] =>
  activeSecs < CURVE_FROM_SECS ? [] : wholeCurve(samples);

/** 点数不够时拉满横轴：相邻两点之间按直线补齐。 */
function stretch(samples: readonly number[], count: number): number[] {
  if (samples.length < 2) return [...samples];
  return Array.from({ length: count }, (_, index) => {
    const at = (index * (samples.length - 1)) / (count - 1);
    const left = Math.floor(at);
    const right = Math.min(samples.length - 1, left + 1);
    return samples[left]! + (samples[right]! - samples[left]!) * (at - left);
  });
}

async function fetchHistory({ rpc }: PageHost, taskId: string): Promise<TaskSpeedHistoryDto | null> {
  try {
    return await rpc.daemon.task.speedHistory({ taskId });
  } catch {
    // 旧主机没有这个方法；曲线从打开页面时开始画。
    return null;
  }
}

/** 下载中的任务最近一分钟的速度，每秒一个；页面不显示时停止。 */
export function useLiveSpeed(taskId: () => string, running: () => boolean): Accessor<readonly number[]> {
  const host = usePageHost();
  const samples = signal<readonly number[]>([]);
  const active = usePageActive();
  effect(() => {
    const id = taskId();
    if (!active() || !running()) return;
    let alive = true;
    let before: readonly number[] = [];
    let own: number[] = [];
    const show = () => samples.set([...before, ...own].slice(-WINDOW));
    untracked(() => {
      samples.set([]);
      void fetchHistory(host, id).then((history) => {
        if (!alive || history === null) return;
        before = lastMinute(history);
        show();
      });
    });
    const timer = setInterval(() => {
      own = [...own, untracked(() => host.data.taskView(id)?.speed) ?? 0].slice(-WINDOW);
      show();
    }, SAMPLE_MS);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  });
  return samples;
}

/** 整个下载过程的三个数字。 */
export const recordStats = (record: TaskSpeedHistoryDto): readonly Stat[] => [
  { key: "average", label: t("speedAverage"), value: fmt.speed(record.transferredBytes / record.activeSecs) },
  { key: "peak", label: t("speedPeak"), value: fmt.speed(record.peakBps) },
  { key: "elapsed", label: t("offlineInfoElapsed"), value: fmt.eta(record.activeSecs) },
];

/** 全程速度记录：显示时取一次，下载中隔几秒刷新；取不到或没有记录时为 null。 */
export function useSpeedHistory(taskId: () => string, running: () => boolean): Accessor<TaskSpeedHistoryDto | null> {
  const host = usePageHost();
  const history = signal<TaskSpeedHistoryDto | null>(null);
  const active = usePageActive();
  effect(() => {
    const id = taskId();
    if (!active() || host.data.readonly()) return;
    const repeat = running();
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = async () => {
      const next = await fetchHistory(host, id);
      if (!alive) return;
      if (next !== null && next.activeSecs > 0 && next.transferredBytes > 0) history.set(next);
      if (repeat) timer = setTimeout(() => void run(), 5 * SAMPLE_MS);
    };
    void run();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  });
  return history;
}
