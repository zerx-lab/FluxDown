// 只建一次的单个任务。请求发出之前记下编号，得到答复才去掉；没有答复时，再提交同一主机的同一链接先用原来的编号去问。
// 主机处理过这个编号就回答当时的结果，没有处理过就按这次的参数建，所以不会重复，也不会用旧参数。
// 记录同时存在本机：外部确认窗关掉后界面随之结束。本机的那份没有 Cookie、请求头与密码。
import { computed, signal, untracked } from "nsh";
import { randomUuid } from "../../shared/files";
import { APPLICATION_ERROR_CODE, type CreateTaskOutcome, type DaemonCreateTasksParams, METHOD, TASK_STATUS, type TaskDto } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { prefs, type TargetSession } from "../../store";
import { answered } from "./deadline";
import { withoutPasswords } from "./options/model";

/** 建任务的请求里没有、要在建好之后再写的部分。 */
export interface Timing {
  /** 建好先不下载。 */
  later: boolean;
  /** 填的计划时间，Unix 秒；0 为没有。 */
  startAt: number;
  /** 提交时还没到计划时间，所以先建为暂停。只在提交时判断一次。 */
  held: boolean;
  /** 字节 / 秒，0 为不限。 */
  limitBps: number;
}

/** 用户要建的一个任务，`params.items` 只有一条。 */
export interface Wanted {
  params: Omit<DaemonCreateTasksParams, "batchId">;
  timing: Timing;
}

export interface Made {
  taskId: string;
  /** 建成的那一次的取值；上次就建好时不是这次填的。 */
  timing: Timing;
  /** 这次与上次填的不同时，任务是按哪次建的：`ignored` 为上次，`unknown` 为看不出来。`finished` 为上次建的已经下载完成。 */
  changes: "applied" | "ignored" | "unknown" | "finished";
}

type Target = Pick<TargetSession, "hostId" | "rpc">;

/** 用同一个编号发过的一种参数。 */
interface Tried extends Wanted {
  /** 填过、但没有存进本机的项。 */
  hidden?: readonly string[];
}

interface Attempt {
  batchId: string;
  /** Unix 毫秒。 */
  at: number;
  tried: readonly Tried[];
}

/** 不知道主机有没有建好。 */
export class Unanswered extends Error {}

const CONFIRM_DELAY_MS = 1000;
/** 主机把编号的结果留 7 天，过后再问会当作新的。 */
const KEEP_MS = 7 * 24 * 3600 * 1000;
const STORE_KEY = "ui.newtask_attempts";
/** 字段含义变了就加一，旧记录不再读取。 */
const VERSION = 1;

// -- 记录 --

/** 这次运行里的，含完整参数，按「主机 + 链接」记。 */
const attempts = signal<ReadonlyMap<string, Attempt>>(new Map());

type Stored = Attempt & { key: string };

/** 本机存下的，包括外部确认窗与上次运行留下的。 */
const stored = computed((): ReadonlyMap<string, Stored> => {
  const text = prefs.get(STORE_KEY, "");
  if (text === "") return new Map();
  const saved = JSON.parse(text) as { version: number; attempts: Stored[] };
  return new Map(saved.version === VERSION ? saved.attempts.map((item) => [item.key, item]) : []);
});

const keyOf = (hostId: string, url: string): string => `${hostId}\n${withoutPasswords(url)}`;

const isFresh = ({ at }: Attempt): boolean => Date.now() - at < KEEP_MS;

function find(key: string): Attempt | undefined {
  const attempt = attempts().get(key) ?? stored().get(key);
  return attempt !== undefined && isFresh(attempt) ? attempt : undefined;
}

/** 上一次添加这个链接还没有得到答复。 */
export const isAwaited = (hostId: string, url: string): boolean => find(keyOf(hostId, url)) !== undefined;

/** 存不下时照常提交，只是重启后问不了。 */
async function store(key: string, attempt: Attempt | null): Promise<void> {
  const others = [...untracked(stored).values()].filter((item) => item.key !== key && isFresh(item));
  const all = attempt === null ? others : [...others, { ...attempt, key, tried: attempt.tried.map(storable) }];
  await prefs.save(STORE_KEY, all.length === 0 ? null : JSON.stringify({ version: VERSION, attempts: all }));
}

function storable({ params, timing, hidden = [] }: Tried): Tried {
  const { cookies = "", headers, httpUser = "", httpPassword = "", proxyUrl = "", referrer = "", ...common } = params.common;
  const proxy = withoutPasswords(proxyUrl);
  const page = withoutPasswords(referrer);
  const items = params.items.map((item) => ({ ...item, url: withoutPasswords(item.url) }));
  const secrets = {
    cookies: cookies !== "",
    headers: Object.keys(headers ?? {}).length > 0,
    httpUser: httpUser !== "",
    httpPassword: httpPassword !== "",
    proxyUrl: proxy !== proxyUrl,
    referrer: page !== referrer,
    url: items.some((item, index) => item.url !== params.items[index]?.url),
  };
  return {
    params: { ...params, common: { ...common, proxyUrl: proxy, referrer: page }, items },
    timing,
    hidden: [...new Set([...hidden, ...Object.entries(secrets).flatMap(([name, present]) => (present ? [name] : []))])],
  };
}

async function remember(key: string, attempt: Attempt): Promise<void> {
  attempts.update((all) => new Map(all).set(key, attempt));
  await store(key, attempt);
}

/** 已经换成另一次请求时不动它。 */
function forget(key: string, { batchId }: Attempt): void {
  if (untracked(attempts).get(key)?.batchId === batchId) attempts.update((all) => new Map([...all].filter(([other]) => other !== key)));
  if (untracked(stored).get(key)?.batchId === batchId) void store(key, null);
}

// -- 建任务 --

/** 请求发出去了，但不知道主机有没有处理。 */
export const isUnconfirmed = (error: unknown): boolean =>
  error instanceof RpcError &&
  (error.is("timeout") || error.is("unavailable")) &&
  error.requestDelivery !== "notSent" &&
  error.data?.dispatchNotDelivered !== true;

/** 主机明确回答了不行。 */
const isAnswer = (error: unknown): error is RpcError => error instanceof RpcError && !error.is("timeout") && !error.is("unavailable");

/** 主机不接受这一个链接，别的链接还能继续提交；没连上、密钥失效等对全部链接都一样。 */
export const isRefusal = (error: unknown): boolean =>
  isAnswer(error) && !error.is("unauthorized") && !error.is("protocolIncompatible") && !error.is("cancelled");

/** 建一个任务。结果不明时抛 `Unanswered`，再调用一次会先问清，不会建出两份。 */
export async function createOnce(target: Target, wanted: Wanted): Promise<Made> {
  const key = keyOf(target.hostId, wanted.params.items[0]!.url);
  const known = untracked(() => find(key));
  if (known !== undefined) {
    const made = await askAgain(target, key, known, wanted);
    if (made !== null) return made;
  }
  const attempt: Attempt = { batchId: randomUuid(), at: Date.now(), tried: [wanted] };
  await remember(key, attempt);
  let unsure = false;
  let outcome: CreateTaskOutcome | undefined;
  try {
    outcome = await ask(target, attempt.batchId, wanted, () => {
      unsure = true;
    });
  } catch (error) {
    // 第一次询问没有答复时，之后的拒绝说明不了它的结果。
    if (!unsure) forget(key, attempt);
    throw error;
  }
  forget(key, attempt);
  if (outcome?.taskId === undefined) throw rejected(outcome);
  return { taskId: outcome.taskId, timing: wanted.timing, changes: "applied" };
}

/** 用原来的编号带这次的参数去问。没有建成，或建好后又被删掉时为 null，可以换编号重新建。 */
async function askAgain(target: Target, key: string, known: Attempt, wanted: Wanted): Promise<Made | null> {
  const attempt: Attempt = { ...known, tried: [...known.tried.filter((other) => changedFields(other, wanted).length > 0), wanted] };
  await remember(key, attempt);
  const outcome = await ask(target, attempt.batchId, wanted).catch((error: unknown) => {
    // 这一次没有发出，说明不了上一次的结果；主机明确拒绝时照实说，编号仍留着。
    throw isAnswer(error) ? error : new Unanswered();
  });
  const made = outcome?.taskId === undefined ? null : await inspect(target, outcome.taskId, attempt.tried, wanted);
  forget(key, attempt);
  return made;
}

/** 编号相同，主机只处理一次，之后都回答第一次的结果。 */
async function ask({ rpc }: Target, batchId: string, { params }: Wanted, onUnsure = () => {}): Promise<CreateTaskOutcome | undefined> {
  const send = async () => (await answered(rpc.daemon.task.createMany({ batchId, ...params }))).results[0];
  try {
    return await send();
  } catch (error) {
    if (!isUnconfirmed(error)) throw error;
  }
  onUnsure();
  await new Promise<void>((resolve) => setTimeout(resolve, CONFIRM_DELAY_MS));
  return send().catch((error: unknown) => {
    throw isAnswer(error) ? error : new Unanswered();
  });
}

function rejected(outcome: CreateTaskOutcome | undefined): Error {
  const data = outcome?.error ?? { code: "internal" as const, retryable: false };
  // 回执里没有说明文字；错误码不给用户看。
  return new RpcError({ code: APPLICATION_ERROR_CODE, message: "", method: METHOD.DAEMON_TASK_CREATE_MANY, data });
}

// -- 任务是按哪次的参数建的 --

/** 直接问主机：推送可能还没到，其他主机的任务表也没有载入。任务已经不在时为 null。 */
async function inspect({ rpc }: Target, taskId: string, tried: readonly Tried[], wanted: Wanted): Promise<Made | null> {
  let task: TaskDto;
  try {
    task = await answered(rpc.daemon.task.get({ taskId }));
  } catch (error) {
    if (isAnswer(error) && error.is("notFound")) return null;
    throw new Unanswered();
  }
  const applied: Made = { taskId, timing: wanted.timing, changes: "applied" };
  // 说「已开始下载」就错了：什么也不会再下载。
  if (task.status === TASK_STATUS.completed) return { ...applied, changes: "finished" };
  const others = tried.filter((other) => other !== wanted);
  if (others.length === 0) return applied;
  // 只用来判断改动有没有应用，读不到时按看不出来处理。
  const info = await answered(rpc.daemon.task.editInfo({ taskId })).catch(() => null);
  const actual: Facts = {
    ...task,
    startPaused: task.status === TASK_STATUS.paused,
    ...(info === null ? {} : { segments: info.segments, userAgent: info.properties.userAgent, cookies: info.cookiesConfigured }),
  };
  const verdicts = others.map((other) => ({ other, by: builtBy(actual, other, wanted) }));
  const earlier = verdicts.find(({ by }) => by === "other")?.other;
  if (earlier !== undefined) {
    return { taskId, timing: earlier.timing, changes: changedFields(earlier, wanted).some(isChosen) ? "ignored" : "applied" };
  }
  const unclear = verdicts.some(({ other, by }) => by === null && changedFields(other, wanted).some(isChosen));
  return unclear ? { ...applied, changes: "unknown" } : applied;
}

/** 能从建好的任务上看出来的取值。 */
type Facts = Partial<Record<(typeof VISIBLE)[number], unknown>>;
const VISIBLE = ["url", "startPaused", "saveDir", "fileName", "queueId", "referrer", "proxyUrl", "segments", "userAgent", "cookies"] as const;

function builtBy(actual: Facts, other: Tried, wanted: Wanted): "other" | "wanted" | null {
  const before = fieldsOf(other);
  const now = fieldsOf(wanted);
  const changed = new Set(changedFields(other, wanted));
  for (const name of VISIBLE) {
    const value = actual[name];
    if (!changed.has(name) || value === undefined) continue;
    // Cookie 的内容读不到，只知道有没有。
    const plain = (field: unknown) => (name === "cookies" ? Boolean(field) : (field ?? ""));
    if (plain(before[name]) === plain(now[name])) continue;
    if (value === plain(now[name])) return "wanted";
    // 存在本机的那份去掉了登录信息，不是上次真正填的。
    if (value === plain(before[name]) && other.hidden?.includes(name) !== true) return "other";
  }
  return null;
}

/** 请求里会影响结果的取值；视频流等提示由程序判断，不算。 */
function fieldsOf({ params: { common, items, categoryRoute } }: Wanted): Readonly<Record<string, unknown>> {
  const { startPaused = false, ...options } = common;
  const [item] = items;
  return { ...options, startPaused, url: item?.url, fileName: item?.fileName, checksum: item?.checksum, routed: categoryRoute != null };
}

function changedFields(other: Tried, wanted: Wanted): string[] {
  const before = fieldsOf(other);
  const now = fieldsOf(wanted);
  const plain = (value: unknown) => JSON.stringify(value ?? "");
  const names = new Set([...Object.keys(before), ...Object.keys(now)]);
  // 网址里的登录信息没有存下时无从比较，要算作可能改过。
  const isHidden = (name: string) => name !== "url" && other.hidden?.includes(name) === true;
  const changed = [...names].filter((name) => plain(before[name]) !== plain(now[name]) && !isHidden(name));
  const { later, startAt } = other.timing;
  return later !== wanted.timing.later || startAt !== wanted.timing.startAt ? [...changed, "start"] : changed;
}

/** `startPaused` 会因为计划时间到了而自己变，用户改没改看 `start`。 */
const isChosen = (name: string): boolean => name !== "startPaused";
