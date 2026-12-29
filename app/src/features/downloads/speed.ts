// 总下载速度：最近一分钟的曲线，以及 MB/s 与 Mbps 的切换。
import type { Accessor } from "nsh";
import { computed, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { appVisible } from "../../shell";
import { prefs, session, transferIds, transfers } from "../../store";

const UNIT_KEY = "mobile.speed_unit";

/** 全应用的实时速度一起变，重启后保留。 */
export function toggleSpeedUnit(): void {
  Haptics.selection();
  void prefs.set(UNIT_KEY, untracked(() => prefs.get(UNIT_KEY, "bytes")) === "bits" ? "bytes" : "bits");
}

/** 曲线显示 60 个采样；多一个，左移时不露出缺口。 */
const WINDOW = 61;
const SAMPLE_MS = 1000;
/** 同时传输的任务更多时不逐个取记录，曲线从现在画起。 */
const BACKFILL_LIMIT = 8;

/** 主机为每个任务记着速度，合起来补上打开应用之前的那一分钟。有一个取不到就不补，免得画得偏低。 */
async function lastMinute(taskIds: readonly string[]): Promise<readonly number[]> {
  if (taskIds.length > BACKFILL_LIMIT) return [];
  const { speedHistory } = session.rpc.daemon.task;
  const total = new Array<number>(WINDOW).fill(0);
  let longest = 0;
  try {
    for (const history of await Promise.all(taskIds.map((taskId) => speedHistory({ taskId })))) {
      // 刚开始的任务还没有记录。
      if (history === null) continue;
      const { bucketSecs, samples } = history;
      const width = Math.max(1, bucketSecs);
      const seconds = Math.min(WINDOW, samples.length * width);
      longest = Math.max(longest, seconds);
      for (let back = 0; back < seconds; back += 1) {
        total[WINDOW - 1 - back]! += samples[samples.length - 1 - Math.floor(back / width)]!;
      }
    }
  } catch {
    return [];
  }
  return total.slice(WINDOW - longest);
}

/** 每秒一个采样。切换标签不中断；应用不可见、没有传输或与主机断开时停止，再开始时重新取前一分钟。 */
export function useTotalSpeed(): Accessor<readonly number[]> {
  const samples = signal<readonly number[]>([]);
  // 断开后速度停在最后的数值，照着画会多出一段没有发生过的下载。
  const running = computed(() => appVisible() && transfers().count > 0 && !session.readonly());
  effect(() => {
    session.sessionId();
    if (!running()) return;
    let alive = true;
    let before: readonly number[] = [];
    let own: number[] = [];
    const show = () => samples.set([...before, ...own].slice(-WINDOW));
    untracked(() => {
      show();
      void lastMinute(transferIds()).then((history) => {
        if (!alive || history.length === 0) return;
        before = history;
        show();
      });
    });
    const timer = setInterval(() => {
      own = [...own, untracked(transfers).downloadBps].slice(-WINDOW);
      show();
    }, SAMPLE_MS);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  });
  return samples;
}
