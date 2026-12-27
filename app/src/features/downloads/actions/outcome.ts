// 动作的结果：成功数、失败数与第一个失败原因，以及怎样告诉用户。
import { Haptics } from "nsh/mobile";
import { isCancelled } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, toast } from "../../../shell";

export interface Outcome {
  done: number;
  failed: number;
  /** 第一个失败的原因；没有失败时为 `null`。 */
  error: unknown;
}

export const NOTHING: Outcome = { done: 0, failed: 0, error: null };

export const merge = (left: Outcome, right: Outcome): Outcome => ({
  done: left.done + right.done,
  failed: left.failed + right.failed,
  error: left.error ?? right.error,
});

/** 一次调用处理 `count` 个任务，要么都成功，要么都失败。 */
export async function attempt(count: number, call: () => Promise<unknown>): Promise<Outcome> {
  if (count === 0) return NOTHING;
  try {
    await call();
    return { done: count, failed: 0, error: null };
  } catch (error) {
    return { done: 0, failed: count, error };
  }
}

const LANES = 4;

/** 协议没有批量方法的动作：逐个执行，同时最多 4 个，一个失败不影响其余。 */
export async function each<Item>(items: readonly Item[], call: (item: Item) => Promise<unknown>): Promise<Outcome> {
  const result: Outcome = { ...NOTHING };
  let next = 0;
  const lane = async (): Promise<void> => {
    while (next < items.length) {
      const item = items[next] as Item;
      next += 1;
      try {
        await call(item);
        result.done += 1;
      } catch (error) {
        result.failed += 1;
        result.error ??= error;
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(LANES, items.length) }, lane));
  return result;
}

/** 主机不会处理、因此没有处理的任务：原因 → 个数。 */
export type Skipped = ReadonlyMap<string, number>;

const NONE: Skipped = new Map();

/** 按 `reasonFor` 分开：给出原因的跳过并计数，其余照常处理。 */
export function split<Item>(
  items: readonly Item[],
  reasonFor: (item: Item) => string | null,
): { ready: Item[]; skipped: Skipped } {
  const ready: Item[] = [];
  const skipped = new Map<string, number>();
  for (const item of items) {
    const reason = reasonFor(item);
    if (reason === null) ready.push(item);
    else skipped.set(reason, (skipped.get(reason) ?? 0) + 1);
  }
  return { ready, skipped };
}

/** 总数与各个原因。原因不止一个时各自带上个数，句末的句号随之去掉。 */
export function tally(skipped: Skipped): { n: number; reasons: string } {
  const reasons = [...skipped]
    .map(([reason, n]) => (skipped.size === 1 ? reason : t("appSkippedReason", { reason: reason.replace(/[。.]$/, ""), n })))
    .join(" · ");
  return { n: [...skipped.values()].reduce((sum, count) => sum + count, 0), reasons };
}

/** 在 `text` 后面说明跳过了几个、为什么；`text` 为 `null` 时一个都没有处理。 */
export function withSkipped(text: string | null, skipped: Skipped): string {
  const { n, reasons } = tally(skipped);
  if (text === null) return t("appSkippedAll", { n, reasons });
  return n === 0 ? text : t("appSkippedSome", { text, n, reasons });
}

export function reportFailure(error: unknown, host?: string): void {
  if (isCancelled(error)) return;
  Haptics.notification("error");
  toast.show({ tone: "error", text: reasonOf(error, host) });
}

export interface ReportOptions {
  /** 请求发往的主机名，缺省为当前主机。等待期间换过主机时，原因里要写原来那台。 */
  host?: string;
  /** 事先排除、没有发给主机的任务。 */
  skipped?: Skipped;
}

/**
 * 单个任务的结果在界面上看得见，只提示失败；批量写明成功数，有失败或跳过的再加上个数与原因。
 * `summary` 给出成功数的说明。返回是否对全部目标生效：有失败、有跳过的，或一个都没有处理时为 `false`。
 */
export function report(
  { done, failed, error }: Outcome,
  summary: (done: number) => string,
  { host, skipped = NONE }: ReportOptions = {},
): boolean {
  if (failed > 0 && done + failed + skipped.size > 1) {
    Haptics.notification("error");
    const text = t("remoteBatchPartial", { done, failed, reason: reasonOf(error, host) });
    toast.show({ tone: "error", text: withSkipped(text, skipped) });
  } else if (failed > 0) reportFailure(error, host);
  else if (skipped.size > 0) toast.show({ text: withSkipped(done > 0 ? summary(done) : null, skipped) });
  else if (done > 1) toast.show({ text: summary(done) });
  return failed === 0 && skipped.size === 0 && done > 0;
}
