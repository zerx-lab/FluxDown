// 批量添加：把多个链接投到一台主机。面板关掉、换主机都不影响；界面重建或应用重启后按本机记录找回。
// 没有添加的放回表单，结果只处理一次。
import { batch, effect, signal, untracked } from "nsh";
import { bridge, launch } from "../../../bridge";
import { t } from "../../../i18n";
import { randomUuid } from "../../../shared/files";
import { IMPORT_CHUNK_SIZE } from "../../../shared/links";
import { router, toast } from "../../../shell";
import { hosts, session, type TargetSession } from "../../../store";
import { logFailure } from "../../../store/log";
import { highlightCreated } from "../created";
import { answered, openInTime } from "../deadline";
import { secretOptions, storable } from "../draft";
import { publish } from "../late";
import { type OptionId, withoutPasswords } from "../options/model";
import { notListed } from "./check";
import { type BatchRecord, type Failure, readRecords, writeRecord } from "./records";
import { beginImport, createAtOnce, type Ending, followImport, hasEnded, type Progress } from "./send";
import { doneToast, failureOf, missedReason } from "./text";
import type { BatchItem, BatchLink, BatchOrigin } from "./types";

export type Stage =
  | ({ step: "running"; stopping: boolean } & Progress)
  /** 正在找回，或核对哪些已经添加。 */
  | { step: "checking" }
  /** 连不上主机，还不知道哪些已经添加。 */
  | { step: "unknown"; failure: Failure }
  /** `links` 确定没有添加。 */
  | { step: "missed" }
  | { step: "done"; taskIds: readonly string[] };

export interface Run {
  readonly id: string;
  readonly hostId: string;
  readonly total: number;
  /** 没有确认已添加的链接。 */
  readonly links: readonly BatchLink[];
  /** 见 `BatchRecord.state`。 */
  readonly state: BatchRecord["state"];
  readonly failure: Failure | null;
  readonly stopped: boolean;
  readonly origin: BatchOrigin;
  readonly stage: Stage;
}

/** 很快就有结果时不闪过进度。 */
const SHOW_DELAY_MS = 300;
/** 刚中断时主机可能还在写最后一块；过早核对会把它们当成没有添加，放回表单再提交就重复了。 */
const SETTLE_MS = 1500;

const runs = signal<ReadonlyMap<string, Run>>(new Map());
/** 归面板说明的批次；其余的有了结果用提示说。 */
const shownId = signal<string | null>(null);
/** 刚提交，还在等是不是马上就有结果。 */
const starting = signal(false);
/** 停下还在进行的批次。 */
const stops = new Map<string, () => void>();

export const shownRun = (): Run | null => runs().get(shownId() ?? "") ?? null;

/** 面板该显示批量添加的进度或结果，而不是表单。 */
export const batchShown = (): boolean => !starting() && shownRun() !== null;

const busy = ({ stage: { step } }: Run): boolean => step === "running" || step === "checking";

/** 外部确认窗关掉后会话随之结束，添加会中断：有进展时不让关。 */
export const batchHoldsPanel = (): boolean => launch.surface === "capture" && [...runs().values()].some(busy);

/** 面板里的批次走到哪了；很久不变就是主机没有回应。 */
export function batchProgress(): string {
  const run = shownRun();
  if (run === null) return "";
  return run.stage.step === "running" ? `${run.id} ${run.stage.done}` : `${run.id} ${run.stage.step}`;
}

/** 每个批次的链接只整理一次：进度变化时 `links` 还是同一个。 */
const linkKeys = new WeakMap<readonly BatchLink[], ReadonlySet<string>>();

/** 正在把这个链接添加到 `hostId`、或还没有核对完有没有添加的批次。 */
export function batchWith(hostId: string, url: string): Run | null {
  const plain = withoutPasswords(url);
  const found = [...runs().values()].find((run) => {
    if (run.hostId !== hostId || !(busy(run) || run.stage.step === "unknown")) return false;
    const keys = linkKeys.get(run.links) ?? new Set(run.links.map(({ key }) => withoutPasswords(key)));
    linkKeys.set(run.links, keys);
    return keys.has(plain);
  });
  return found ?? null;
}

/** 这些链接已经用别的办法添加到 `hostId`：没有成功的批次里不再留着，免得放回来又添加一次。 */
export function dropAdded(hostId: string, urls: readonly string[]): void {
  if (urls.length === 0) return;
  const added = new Set(urls.map(withoutPasswords));
  for (const run of untracked(runs).values()) {
    if (run.hostId !== hostId || (run.stage.step !== "missed" && run.stage.step !== "unknown")) continue;
    const left = run.links.filter(({ key }) => !added.has(withoutPasswords(key)));
    if (left.length < run.links.length) narrowBatch(run, left.map(({ key }) => key));
  }
}

const find = (id: string): Run | undefined => untracked(runs).get(id);

function change(id: string, patch: Partial<Run>): void {
  runs.update((all) => {
    const run = all.get(id);
    return run === undefined ? all : new Map(all).set(id, { ...run, ...patch });
  });
}

/** 改动并记到本机。 */
async function keep(id: string, patch: Partial<Run>): Promise<void> {
  change(id, patch);
  const run = find(id);
  if (run === undefined) return;
  const { hostId, total, links, state, failure, stopped, origin } = run;
  await writeRecord(id, {
    id,
    hostId,
    total,
    links: links.map((item) => item.link),
    state,
    failure,
    stopped,
    form: storable({ ...origin.seed, text: "", literal: [], removed: [] }),
    lost: lostOf(run),
  });
}

/** 重启之后要重新填的选项；写在链接里的密码也算。 */
function lostOf({ links, origin }: Run): OptionId[] {
  const inLinks = links.some(({ link }) => withoutPasswords(link) !== link);
  return [...new Set<OptionId>([...origin.lost, ...secretOptions(origin.seed), ...(inLinks ? (["auth"] as const) : [])])];
}

function forget(id: string): void {
  stops.delete(id);
  runs.update((all) => new Map([...all].filter(([key]) => key !== id)));
}

// -- 开始 --

/**
 * 开始即返回。提交它的面板还开着（`isOpen`）时由面板显示；已经关掉时结果只用提示说，不占用后来打开的面板。
 * 连上之后、请求发出之前调用 `onSending`。主机连不上或请求没有发出时拒绝。
 */
export async function startImport(
  hostId: string,
  items: readonly BatchItem[],
  origin: BatchOrigin,
  { isOpen, onSending }: { isOpen: () => boolean; onSending: () => void },
): Promise<void> {
  // 单独开一条：换主机会关掉当前会话，核心里的导入随之中止。
  const target = await openInTime(hostId, { own: true });
  onSending();
  const direct = items.length <= IMPORT_CHUNK_SIZE;
  let id: string;
  try {
    id = direct ? randomUuid() : await beginImport(target, items);
  } catch (error) {
    void target.close();
    throw error;
  }
  const run: Run = {
    id,
    hostId,
    total: items.length,
    links: items.map(({ key, link }) => ({ key, link })),
    state: direct ? "check" : "live",
    failure: null,
    stopped: false,
    origin,
    stage: { step: "running", done: 0, failed: 0, retry: null, stopping: false },
  };
  const shown = isOpen();
  batch(() => {
    runs.update((all) => new Map(all).set(id, run));
    if (!shown) return;
    starting.set(true);
    shownId.set(id);
  });
  await keep(id, {});

  let ending: Promise<Ending | null>;
  if (direct) {
    const abort = new AbortController();
    stops.set(id, () => abort.abort());
    ending = createAtOnce(id, target, items, abort.signal, (progress) => advance(id, progress));
  } else {
    ending = follow(id, target);
  }
  const settled = ending.then((result) => settle(id, target, result));
  await Promise.race([settled, new Promise((resolve) => setTimeout(resolve, SHOW_DELAY_MS))]);
  if (shown) starting.set(false);
}

function advance(id: string, progress: Progress): void {
  const stage = find(id)?.stage;
  change(id, { stage: { step: "running", stopping: stage?.step === "running" && stage.stopping, ...progress } });
}

function follow(id: string, target: TargetSession): Promise<Ending | null> {
  stops.set(id, () => {
    target.rpc
      .call("session.importCancel", { importId: id })
      .catch((error: unknown) => logFailure(bridge, "session.importCancel", error));
  });
  return followImport(id, target, (progress) => advance(id, progress));
}

// -- 结束 --

/** 先记下没有确认的，再让核心丢掉结果：中途退出也能接着核对。`ending` 为 null：会话没了，导入随之中止。 */
async function settle(id: string, target: TargetSession, ending: Ending | null): Promise<void> {
  const run = find(id);
  stops.delete(id);
  if (run === undefined) {
    void target.close();
    return;
  }
  if (ending === null) {
    await keep(id, { state: "check" });
    await check(id, target);
    return;
  }
  const { failure, stopped } = ending;
  const links = ending.missed.flatMap((index) => run.links[index] ?? []);
  const told = tell({ ...run, failure, stopped }, links, !ending.unsure);
  if (links.length > 0) await keep(id, { links, failure, stopped, state: ending.unsure ? "check" : "missed" });
  else await writeRecord(id, null);
  if (run.state === "live") await target.importAck(id);
  if (links.length > 0 && ending.unsure) {
    await check(id, target);
    return;
  }
  void target.close();
  finish(id, links.length > 0 ? { step: "missed" } : { step: "done", taskIds: ending.taskIds }, told);
}

/** 有了结论的链接可能还在后来打开的面板或草稿里。`final` 时 `left` 确定没有添加。返回已经在那里说明了的。 */
function tell(run: Run, left: readonly BatchLink[], final: boolean): ReadonlySet<string> {
  const { hostId, links, origin } = run;
  const keys = new Set(left.map(({ key }) => key));
  const added = links.flatMap(({ key }) => (keys.has(key) ? [] : [key]));
  dropAdded(hostId, added);
  const reason = missedReason(run);
  const place = untracked(() => hosts.name(hostId));
  const missed = final ? left.map(({ key }) => ({ url: key, reason })) : [];
  return publish({ targets: [`host:${hostId}`], device: null, place, added, missed, uncertain: [] }, origin);
}

/** 核对任务表，只留下没有添加的。`open` 用完即关；它已经结束时另开一条。 */
async function check(id: string, open: TargetSession | null): Promise<void> {
  const run = find(id);
  if (run === undefined) return;
  change(id, { stage: { step: "checking" } });
  if (open !== null) await new Promise((resolve) => setTimeout(resolve, SETTLE_MS));
  try {
    const target = await reuse(run.hostId, open);
    const links = await answered(notListed(target.rpc, run.links)).finally(() => void target.close());
    const told = tell(run, links, true);
    if (links.length > 0) await keep(id, { links, state: "missed" });
    else await writeRecord(id, null);
    finish(id, links.length > 0 ? { step: "missed" } : { step: "done", taskIds: [] }, told);
  } catch (error) {
    finish(id, { step: "unknown", failure: failureOf(error) });
  }
}

function reuse(hostId: string, open: TargetSession | null): Promise<TargetSession> {
  if (open !== null && !untracked(() => hasEnded(open))) return Promise.resolve(open);
  void open?.close();
  return openInTime(hostId, { own: true });
}

/** `told` 是开着的面板已经说明了的链接；没有成功的都在里面时不再弹提示。 */
function finish(id: string, stage: Stage, told: ReadonlySet<string> = new Set()): void {
  change(id, { stage });
  if (untracked(shownId) === id) return;
  if (stage.step === "missed" && find(id)?.links.every(({ key }) => told.has(key))) return;
  report(id);
}

/** 面板之外的提示；全部添加成功的到此为止。 */
function report(id: string): void {
  const run = find(id);
  if (run === undefined || busy(run)) return;
  const { hostId, links, total, stage } = run;
  if (stage.step === "done") {
    forget(id);
    toast.show(doneToast(hostId, total));
    if (untracked(() => session.hostId()) === hostId) highlightCreated(stage.taskIds);
    return;
  }
  const host = untracked(() => hosts.name(hostId));
  toast.show({
    tone: "warning",
    text: stage.step === "missed" ? t("appBatchMissedOn", { n: links.length, host }) : t("appBatchUnknownOn", { host }),
    action: {
      label: t("appView"),
      onPress: () => {
        shownId.set(id);
        router.present({ name: "newTask" });
      },
    },
  });
}

// -- 面板里的动作 --

/** 面板收起后调用：还在进行的继续，有了结果的改用提示说。 */
export function leaveBatch(): void {
  const id = untracked(shownRun)?.id;
  hideBatch();
  if (id !== undefined) report(id);
}

/** 回到表单，进行中的继续。 */
export function hideBatch(): void {
  shownId.set(null);
}

/** 已经添加的保留，剩下的放回表单。 */
export function stopBatch({ id, stage }: Run): void {
  if (stage.step !== "running") return;
  change(id, { stage: { ...stage, stopping: true } });
  stops.get(id)?.();
}

/** 结果已经处理。面板正显示着的别的批次不受影响。 */
export function closeBatch({ id }: Run): void {
  batch(() => {
    if (untracked(shownId) === id) shownId.set(null);
    forget(id);
  });
  void writeRecord(id, null);
}

/** 用户不再等核对，要把剩下的全部放回：当作没有添加，它们可以再次提交。 */
export function acceptBatch({ id, stage }: Run): void {
  if (stage.step === "unknown") void keep(id, { state: "missed", stage: { step: "missed" } });
}

/** 放回之后又添加成功了一部分：批次里只留 `keys`，免得再放回一次时重复。 */
export function narrowBatch(run: Run, keys: readonly string[]): void {
  const left = new Set(keys);
  const links = run.links.filter(({ key }) => left.has(key));
  if (links.length === 0) closeBatch(run);
  else void keep(run.id, { links });
}

// -- 找回 --

/** 用户自己打开面板时在组件体里调用：有正在进行或没处理的结果就先显示它。 */
export function resumeBatch(): void {
  if (untracked(shownRun) !== null) return;
  recover();
  const all = [...untracked(runs).values()];
  const run = all.find((item) => !busy(item)) ?? all[0];
  if (run === undefined) return;
  shownId.set(run.id);
  // 主机可能已经连得上了。
  if (run.stage.step === "unknown") void trackBatch(run.id);
}

/** 启动时调用一次。外部确认窗只管自己的，它没做完的由主界面找回。 */
export function registerBatch(): void {
  if (launch.surface === "capture") return;
  let recovered = false;
  effect(() => {
    // 有了名册才说得出是哪台主机。
    if (recovered || !hosts.loaded()) return;
    recovered = true;
    untracked(recover);
  });
}

function recover(): void {
  const lost = readRecords().filter((record) => find(record.id) === undefined);
  if (lost.length === 0) return;
  runs.update((all) => {
    const next = new Map(all);
    for (const { links: texts, form, lost: missing, ...record } of lost) {
      const stage: Stage = record.state === "missed" ? { step: "missed" } : { step: "checking" };
      const links = texts.map((link) => ({ key: link.split("\n", 1)[0]!, link }));
      const seed = { ...form, text: texts.join("\n"), literal: links.map(({ key }) => key) };
      next.set(record.id, { ...record, links, origin: { capture: null, seed, lost: missing }, stage });
    }
    return next;
  });
  for (const { id, state } of lost) {
    if (state === "missed") report(id);
    else void trackBatch(id);
  }
}

/** 找到还在进行的导入接着跟进；已经不在的核对任务表。连不上主机之后再试也用它。 */
export async function trackBatch(id: string): Promise<void> {
  const run = find(id);
  if (run === undefined) return;
  if (untracked(() => hosts.get(run.hostId)) === undefined) {
    // 主机已经移除，没有地方可以核对，也不会重复。
    await keep(id, { state: "missed", failure: { code: "notFound", reason: null } });
    finish(id, { step: "missed" });
    return;
  }
  if (run.state !== "live") {
    await check(id, null);
    return;
  }
  change(id, { stage: { step: "checking" } });
  let target: TargetSession;
  try {
    target = await openInTime(run.hostId, { own: true });
  } catch (error) {
    finish(id, { step: "unknown", failure: failureOf(error) });
    return;
  }
  // 会话先给出全部没有确认的导入，再给出快照：连上之后还没有这个编号，就是中止了。
  if (untracked(() => target.importUpdate(id)) === undefined) await check(id, target);
  else await settle(id, target, await follow(id, target));
}
