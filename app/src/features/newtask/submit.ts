// 提交表单：一个链接直接建任务，多个链接交给批量添加，设备逐个下发，其他来源自己建。
import { untracked } from "nsh";
import { BridgeError } from "../../bridge";
import { t } from "../../i18n";
import { buildBatch } from "../../shared/links";
import { METHOD_NOT_FOUND_CODE, type CreateTaskRequest } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { hostErrorText, type NewTaskSource, newTaskSources, type PickedFiles, reasonOf } from "../../shell";
import { hosts, type TargetSession } from "../../store";
import { editTask, engineFailure } from "../task/edit";
import { limitToKib } from "../task/rules";
import { type BatchItem, type BatchOrigin, startImport } from "./batch";
import { answered, openInTime } from "./deadline";
import { defaultSegments, type HostDefaults, rememberPlace } from "./defaults";
import { toDevices } from "./deliver";
import type { Destination } from "./destinations";
import type { FormFile, NewTaskForm, Place } from "./form";
import { type FormLink, linkText } from "./formLinks";
import { isPlaylistProbe, listedTasks } from "./lookups";
import type { LinkResult } from "./late";
import { draftOptions, type Options } from "./options/model";
import { type Missed, missedText, namesOf } from "./outcome";
import { createOnce, isAwaited, isRefusal, isUnconfirmed, type Made, type Timing, Unanswered, type Wanted } from "./pending";
import { shownName } from "./results/text";
import { beginSubmit } from "./underway";

export interface How {
  /** 建好先不下载。 */
  later: boolean;
  /** 用户知道链接重复，仍要再下一份。 */
  again: boolean;
}

/** 按下按钮那一刻的表单。之后要等主机、等用户确认，都不再读表单。 */
export interface Submission {
  how: How;
  destination: Destination;
  links: readonly FormLink[];
  files: readonly FormFile[];
  place: Place;
  /** 发给主机的条目，请求头、代理等相同的在一组；发给设备时为空。 */
  groups: readonly (readonly BatchItem[])[];
  timing: Timing;
  /** 整份表单，随批量添加留着：没有成功的放回时照它恢复。 */
  origin: BatchOrigin;
}

/** 发出后没有回音的文件不能原样重发，要重新选。 */
export interface Repick {
  source: NewTaskSource;
  keys: readonly string[];
}

export type Outcome =
  /** 全部交出去了；`taskIds` 是能确定的新任务，`notice` 是建好之后还要用户知道的事，`startAt` 为 0 时已经可以开始。 */
  | { kind: "done"; taskIds: readonly string[]; notice: string | null; startAt: number }
  /** 批量添加已经开始，进度由 `BatchStatus` 显示；`left` 同下，不含交给批量添加的。 */
  | { kind: "running"; notice: string | null; left: readonly string[]; repick?: Repick }
  /** 只有一个链接，下载列表里已经有它：没有提交，由用户决定要不要再下一份。 */
  | { kind: "listed" }
  | { kind: "recording-uncertain" }
  /** 只有一个链接，上次其实已经添加，而且下载完了：这次什么也没有下载。 */
  | { kind: "finished"; taskId: string; text: string }
  /**
   * 没有成功的留在表单，原因已写进 `form.failure`。`left` 是剩下的链接：
   * 面板关掉后 `form.links` 停在旧值，之后只能用它。
   */
  | { kind: "kept"; left: readonly string[]; repick?: Repick };

export interface SubmitHooks {
  /** 中止时不再向设备发送剩下的链接。 */
  signal: AbortSignal;
  /** 提交的面板还开着。 */
  isOpen: () => boolean;
  /** 已经连上，请求即将发出；在这之前什么也没有送出去。可能调用几次。 */
  onSending: () => void;
  /** 一些链接有了结果，它们随后不再算作正在提交。交给批量添加的由批次自己说。 */
  onResult: (result: LinkResult) => void;
}

export const isScheduled = (options: Options): boolean => options.startAt * 1000 > Date.now();

/** 目标主机的默认值还没到时为 null。 */
export function takeSubmission(form: NewTaskForm, how: How): Submission | null {
  return untracked(() => {
    const destination = form.destination();
    const defaults = form.defaults();
    if (destination.kind === "host" && defaults === null) return null;
    const links = form.links();
    const [only] = links;
    // 限速与计划时间只对单个链接有效；录制中的任务不能修改，也没有这两项。
    const { startAt, limitBps } = only !== undefined && links.length === 1 && !form.recordFlv() ? form.optionsOf(only.url) : { startAt: 0, limitBps: 0 };
    const timing: Timing = { later: how.later, startAt, limitBps, held: !how.later && startAt * 1000 > Date.now() };
    return {
      how,
      destination,
      links,
      files: form.files(),
      place: form.place(),
      groups: defaults === null ? [] : groupsOf(form, defaults, how.later || timing.held),
      timing,
      origin: { capture: form.capture, seed: { ...form.snapshot(), files: [], missingFiles: [] }, lost: [] },
    };
  });
}

/** 各条链接的选项可以不同，而一批里只能带一份，所以按选项分组。 */
function groupsOf(form: NewTaskForm, defaults: HostDefaults, startPaused: boolean): BatchItem[][] {
  const links = form.links();
  const place = form.place();
  const probe = form.probe();
  const placement = { saveDir: place.requestDir, queueId: place.queueId, segments: defaultSegments(defaults, place.queueId), startPaused };
  const groups = new Map<string, { items: BatchItem[]; common: CreateTaskRequest }>();
  const drafts = new Map<Options, { group: { items: BatchItem[]; common: CreateTaskRequest }; checksum: string }>();
  const draftOf = (options: Options) => {
    const known = drafts.get(options);
    if (known !== undefined) return known;
    const draft = draftOptions(options, placement, defaults.config);
    const { common } = buildBatch([], draft, true);
    const key = JSON.stringify(common);
    const group = groups.get(key) ?? { items: [], common };
    groups.set(key, group);
    const made = { group, checksum: draft.checksum };
    drafts.set(options, made);
    return made;
  };
  for (const link of links) {
    const { group: shared, checksum } = draftOf(form.optionsOf(link.url));
    let group = shared;
    if (link.form !== null || link.audioUrl !== null) {
      // 成批添加时带不了各自的表单内容与音轨，单独成组就会单独建。
      group = {
        items: [],
        common: {
          ...shared.common,
          ...(link.form === null ? {} : { method: "POST", body: { kind: "urlencoded", raw: link.form } }),
          ...(link.audioUrl === null ? {} : { audioUrl: link.audioUrl }),
        },
      };
      groups.set(`own ${link.url}`, group);
    }
    group.items.push({
      key: link.url,
      link: linkText(link),
      request: { ...group.common, url: link.url, fileName: link.fileName, checksum: checksum || link.checksum },
      ...(link.stream || (links.length === 1 && isPlaylistProbe(probe)) ? { hlsHint: true } : {}),
      ...(link.nameIsHint ? { nameIsHint: true } : {}),
      ...(place.route === null ? {} : { routed: true }),
    });
  }
  return [...groups.values()].map(({ items }) => items);
}

/** 按组建好的结果。 */
export interface Grouped {
  taskIds: readonly string[];
  notice: string | null;
  startAt: number;
}

/**
 * 挑好的一批文件建成一组：请求、目录与队列同那一个链接要建的任务，名称、校验值与 HTTP 认证只属于单个文件，不带。
 * 限速与计划时间逐个写。失败时抛出，原因用 `groupReason`。
 */
export async function submitPicked({ destination, groups, place, timing }: Submission, picked: PickedFiles): Promise<Grouped> {
  const item = groups[0]?.[0];
  if (destination.kind !== "host" || item === undefined) throw new Error("no link to group");
  const { url, saveDir, queueId, segments, cookies, referrer, userAgent, proxyUrl, headers, ignoreTlsErrors } = item.request;
  const release = beginSubmit([`host:${destination.hostId}`], [url]);
  let target: TargetSession | null = null;
  try {
    target = await openInTime(destination.hostId);
    const response = await answered(
      target.rpc.daemon.group.create({
        sourceUrl: url,
        saveDir: saveDir || undefined,
        queueId: queueId || undefined,
        segments,
        cookies: cookies || undefined,
        referrer: referrer || undefined,
        userAgent: userAgent || undefined,
        proxyUrl: proxyUrl || undefined,
        extraHeaders: headers ?? undefined,
        ignoreTlsErrors,
        startPaused: item.request.startPaused,
        ...(place.route === null ? {} : { categoryRoute: place.route }),
        ...picked,
      }),
    );
    rememberPlace(target, place);
    // 只挑了一个时主机不建组，只答 `taskId`。
    const taskIds = (response.taskIds?.length ? response.taskIds : [response.taskId ?? ""]).filter((id) => id !== "");
    const notices = new Set<string>();
    let startAt = 0;
    for (const taskId of taskIds) {
      const timed = await applyTiming(target, { taskId, timing, changes: "applied" });
      if (timed.notice !== null) notices.add(timed.notice);
      startAt = Math.max(startAt, timed.startAt);
    }
    return { taskIds, notice: notices.size === 0 ? null : [...notices].join("\n"), startAt };
  } finally {
    release();
    void target?.close();
  }
}

/** 建组没有成功的原因。请求没有编号，没有答复时只能请用户先看下载列表。 */
export const groupReason = (error: unknown, hostId: string): string =>
  isUnconfirmed(error) ? t("manifestSubmissionUnconfirmed") : submitReason(error, hostId);

export async function submit(form: NewTaskForm, submission: Submission, hooks: SubmitHooks): Promise<Outcome> {
  const { destination } = submission;
  if (submission.origin.seed.recordFlv) return submitRecording(form, submission, hooks);
  if (destination.kind === "devices") return toDevices(form, submission, destination.values, hooks);
  const { hostId } = destination;
  const urls = submission.links.map((link) => link.url);
  const release = beginSubmit([`host:${hostId}`], urls);
  // 表单的连接随面板关闭。主机迟迟不回应时用户可以先走，这里另开一条，等到有结果。
  let target: TargetSession | null = null;
  try {
    target = await openInTime(hostId);
    // 还没有发出就关掉了外部确认窗，那里写着不会下载。
    if (hooks.signal.aborted) return { kind: "kept", left: urls };
    const sent = await sendLinks(form, target, submission, hooks);
    // 链接都有了结果。文件可能还要很久，不该继续占着它们。
    release();
    if (sent.kind !== "sent") return sent;
    if (submission.files.length > 0) hooks.onSending();
    return await finish(form, target, submission, sent);
  } catch (error) {
    if (target !== null) throw error;
    const reason = submitReason(error, hostId);
    form.failure.set(reason);
    hooks.onResult(resultOn(hostId, [], urls.map((url) => ({ url, reason }))));
    return { kind: "kept", left: urls };
  } finally {
    release();
    void target?.close();
  }
}

/** Explicit single-stream creation. Never use normal create/import as a fallback. */
async function submitRecording(form: NewTaskForm, submission: Submission, hooks: SubmitHooks): Promise<Outcome> {
  const { destination, groups, files, links, place, timing } = submission;
  const item = groups[0]?.[0];
  if (destination.kind !== "host" || item === undefined || groups.length !== 1 || groups[0]?.length !== 1 || files.length !== 0 || links.length !== 1) {
    form.failure.set(t("recordHttpFlvHint"));
    return { kind: "kept", left: links.map((link) => link.url) };
  }
  const release = beginSubmit([`host:${destination.hostId}`], [item.key]);
  let target: TargetSession | null = null;
  try {
    target = await openInTime(destination.hostId);
    if (hooks.signal.aborted) return { kind: "kept", left: [item.key] };
    hooks.onSending();
    const { taskId } = await answered(target.rpc.daemon.task.recordFlv({
      request: { ...item.request, segments: 1, checksum: "" },
      ...(place.route === null ? {} : { categoryRoute: place.route }),
    }));
    rememberPlace(target, place);
    const timed = await applyTiming(target, { taskId, timing, changes: "applied" });
    hooks.onResult(resultOn(destination.hostId, [item.key], []));
    return { kind: "done", taskIds: [taskId], ...timed };
  } catch (error) {
    if (target !== null && isUnconfirmed(error)) {
      // This endpoint has no idempotency key. Retrying automatically could record twice.
      form.remove([item.key]);
      return { kind: "recording-uncertain" };
    }
    const reason = error instanceof RpcError && (error.code === METHOD_NOT_FOUND_CODE || error.is("unsupported"))
      ? t("recordHttpFlvUnsupported")
      : submitReason(error, destination.hostId);
    form.failure.set(reason);
    hooks.onResult(resultOn(destination.hostId, [], [{ url: item.key, reason }]));
    return { kind: "kept", left: [item.key] };
  } finally {
    release();
    void target?.close();
  }
}

const resultOn = (hostId: string, added: readonly string[], missed: LinkResult["missed"]): LinkResult => ({
  targets: [`host:${hostId}`],
  device: null,
  place: hosts.name(hostId),
  added,
  missed,
  uncertain: [],
});

/** 链接的结果。`missed` 是主机不接受的，其余都交出去了。 */
interface Sent {
  kind: "sent";
  taskIds: readonly string[];
  notices: readonly string[];
  startAt: number;
  missed: readonly Missed[];
  running: boolean;
}

async function sendLinks(
  form: NewTaskForm,
  target: TargetSession,
  submission: Submission,
  hooks: SubmitHooks,
): Promise<Sent | Extract<Outcome, { kind: "listed" | "finished" | "kept" }>> {
  const { how, links, files, place, groups } = submission;
  const single = links.length === 1;
  const nameOf = (url: string) => shownName(links.find((link) => link.url === url)!, null);
  const { alone, together } = split(target.hostId, groups);
  const done: string[] = [];
  const taskIds: string[] = [];
  const notices: string[] = [];
  const missed: Missed[] = [];
  let startAt = 0;
  /** `unsent` 没有发出，原因同最后一个没有成功的。 */
  const tell = (unsent: readonly string[] = []) => {
    const reason = missed.at(-1)?.reason ?? "";
    const left = [...missed.map((item) => ({ url: item.key, reason: item.reason })), ...unsent.map((url) => ({ url, reason }))];
    if (done.length + left.length > 0) hooks.onResult(resultOn(target.hostId, done, left));
  };
  /** 整台主机的问题：剩下的也不用试了，写明哪些没有发出。 */
  const stopAt = (rest: readonly BatchItem[]): Outcome & { kind: "kept" } => {
    if (done.length > 0) form.remove(done);
    const unsent = rest.map((item) => item.key);
    tell(unsent);
    const names = unsent.length === 0 ? [] : [t("appNewUnsentNames", { names: namesOf(unsent.map(nameOf)) })];
    form.failure.set([...notices, missedText(missed, links.length), ...names].join("\n"));
    return { kind: "kept", left: [...missed.map((item) => item.key), ...unsent] };
  };

  for (const [index, item] of alone.entries()) {
    const known = isKnown(target.hostId, item);
    // 列表里的可能正是没有答复的那一次建的，那时先问清，不当作重复。
    if (single && !how.again && !known && files.length === 0 && listedTasks(target.data, [item.key]).size > 0) {
      hooks.onResult(resultOn(target.hostId, [], [{ url: item.key, reason: t("appNewKnownTitle") }]));
      return { kind: "listed" };
    }
    try {
      const wanted = wantedOf(item, place, submission.timing);
      hooks.onSending();
      // 主机的批量接口不收表单内容与音轨；同一个地址换了表单就是另一个文件，也不能按地址认作重复。
      const separate = item.request.body !== undefined || item.request.audioUrl !== undefined || (single && how.again && !known);
      const made = separate ? await createSeparately(target, item, wanted) : await createOnce(target, wanted);
      if (made.changes === "finished") {
        const text = t("appNewFinishedBefore", { name: nameOf(item.key) });
        done.push(item.key);
        if (single && files.length === 0) {
          tell();
          return { kind: "finished", taskId: made.taskId, text };
        }
        notices.push(text);
        continue;
      }
      taskIds.push(made.taskId);
      if (made.changes !== "applied") {
        notices.push(t(made.changes === "ignored" ? "appNewEarlier" : "appNewEarlierUnclear", { name: nameOf(item.key) }));
      }
      const timed = await applyTiming(target, made);
      if (timed.notice !== null) notices.push(timed.notice);
      startAt = timed.startAt;
      done.push(item.key);
    } catch (error) {
      missed.push({ key: item.key, name: nameOf(item.key), reason: submitReason(error, target.hostId) });
      // 主机只是不接受这一个：记下来，其余的照常提交。
      if (!isRefusal(error)) return stopAt([...alone.slice(index + 1), ...together]);
    }
  }
  if (together.length > 0) {
    try {
      await startImport(target.hostId, together, submission.origin, hooks);
    } catch (error) {
      const reason = submitReason(error, target.hostId);
      missed.push(...together.map(({ key }) => ({ key, name: nameOf(key), reason })));
      return stopAt([]);
    }
  }
  tell();
  // 已经建好的不留在表单里，免得再提交一次。
  if (missed.length > 0 && done.length > 0) form.remove(done);
  return { kind: "sent", taskIds, notices, startAt, missed, running: together.length > 0 };
}

/** 提交文件，并汇总全部结果。 */
async function finish(form: NewTaskForm, target: TargetSession, submission: Submission, sent: Sent): Promise<Outcome> {
  const { links, files, place } = submission;
  const { notices, startAt, missed, running } = sent;
  if (missed.length < links.length) rememberPlace(target, place);
  const { created, reasons, repick } = files.length > 0 ? await submitFiles(form, target, submission) : NO_FILES;
  const notice = notices.length === 0 ? null : notices.join("\n");
  const left = missed.map((item) => item.key);
  const problems = [...(missed.length === 0 ? [] : [missedText(missed, links.length)]), ...reasons];
  if (running) {
    if (problems.length > 0) form.failure.set(problems.join("\n"));
    return { kind: "running", notice, left, repick };
  }
  if (problems.length === 0) return { kind: "done", taskIds: [...sent.taskIds, ...created], notice, startAt };
  // 只剩文件没有成功时，链接都已经建好。
  if (missed.length === 0) form.remove(links.map((link) => link.url));
  form.failure.set([...notices, ...problems].join("\n"));
  return { kind: "kept", left, repick };
}

/** 上一次添加它没有得到答复。 */
const isKnown = (hostId: string, { key }: BatchItem): boolean => untracked(() => isAwaited(hostId, key));

/** 最大的一组交给批量添加；没有答复过的要先问清，其余各组带着各自的选项，都逐个建。 */
function split(hostId: string, groups: Submission["groups"]): { alone: BatchItem[]; together: readonly BatchItem[] } {
  const fresh = groups.map((group) => group.filter((item) => !isKnown(hostId, item)));
  const largest = fresh.reduce((best, group) => (group.length > best.length ? group : best), []);
  const together = largest.length > 1 ? largest : [];
  const known = groups.flatMap((group) => group.filter((item) => isKnown(hostId, item)));
  return { alone: [...known, ...fresh.filter((group) => group !== together).flat()], together };
}

// -- 一个链接 --

function wantedOf({ request, hlsHint = false, nameIsHint = false }: BatchItem, place: Place, timing: Timing): Wanted {
  const { url, fileName = "", checksum = "", ...common } = request;
  return {
    params: {
      common: { ...common, url: "", fileName: "", checksum: "" },
      items: [{ url, fileName, checksum, hlsHint, nameIsHint }],
      ...(place.route === null ? {} : { categoryRoute: place.route }),
    },
    timing,
  };
}

/** 用户明确要再下一份，或带着表单内容、音轨。这种请求没有编号，没有答复时只能请用户自己看列表。 */
async function createSeparately({ rpc }: TargetSession, item: BatchItem, { params, timing }: Wanted): Promise<Made> {
  const { hlsHint = false, nameIsHint = false } = item;
  const route = params.categoryRoute === undefined ? {} : { categoryRoute: params.categoryRoute };
  const { taskId } = await answered(rpc.daemon.task.create({ request: item.request, hlsHint, nameIsHint, freshDownload: true, ...route }));
  return { taskId, timing, changes: "applied" };
}

/** 建任务的请求里没有限速与计划时间，建好后再写。`startAt` 为 0 时任务已经可以开始。 */
async function applyTiming({ hostId, rpc }: TargetSession, { taskId, timing }: Made): Promise<{ notice: string | null; startAt: number }> {
  const { held, startAt, limitBps } = timing;
  // 等答复期间计划时间可能已经过了：主机不会再到点开始它，直接恢复。
  const due = held && startAt * 1000 <= Date.now();
  const scheduled = held && !due;
  const reasonFor = (error: unknown) => engineFailure(error, hosts.name(hostId));
  const notices: string[] = [];
  if (scheduled || limitBps > 0) {
    try {
      await answered(
        editTask(rpc, taskId, {
          ...(scheduled ? { scheduledAt: startAt } : {}),
          ...(limitBps > 0 ? { downloadLimitKib: limitToKib(limitBps) } : {}),
        }),
      );
    } catch (error) {
      notices.push(t(scheduled ? "appNewScheduleFailed" : "appNewLimitFailed", { reason: reasonFor(error) }));
    }
  }
  if (due) {
    try {
      await answered(rpc.daemon.task.resume({ taskId }));
    } catch (error) {
      notices.push(t("appNewScheduleFailed", { reason: reasonFor(error) }));
    }
  }
  return { notice: notices.length === 0 ? null : notices.join("\n"), startAt: scheduled ? startAt : 0 };
}

function submitReason(error: unknown, hostId: string): string {
  const host = hosts.name(hostId);
  if (error instanceof Unanswered) return t("appNewUnconfirmed", { host });
  if (isUnconfirmed(error)) return t("appNewUnconfirmedAgain", { host });
  if (error instanceof BridgeError) return hostErrorText(hostId, error);
  return reasonOf(error, host);
}

// -- 其他来源 --

interface FileResult {
  created: readonly string[];
  /** 没有成功的原因；成功的已从表单移走。 */
  reasons: readonly string[];
  repick: Repick | undefined;
}

const NO_FILES: FileResult = { created: [], reasons: [], repick: undefined };

async function submitFiles(form: NewTaskForm, target: TargetSession, { files, place, how }: Submission): Promise<FileResult> {
  const created: string[] = [];
  const reasons: string[] = [];
  let repick: Repick | undefined;
  for (const source of newTaskSources()) {
    const items = files.filter((file) => file.source === source.id).map((file) => file.item);
    const sessionId = untracked(() => target.sessionId());
    if (items.length === 0) continue;
    if (sessionId === null) return { created, reasons: [t("mobileHostConnFailed")], repick };
    const result = await source.submit(items, { sessionId, saveDir: place.requestDir, queueId: place.queueId, startPaused: how.later });
    const failed = new Set(result.failed.map((item) => item.name));
    const spent = new Set(result.failed.flatMap((item) => (item.spent === true ? [item.name] : [])));
    form.removeFiles(items.filter((item) => !failed.has(item.name)).map((item) => item.key));
    if (spent.size > 0) repick = { source, keys: items.filter((item) => spent.has(item.name)).map((item) => item.key) };
    created.push(...result.created);
    reasons.push(...result.failed.map((item) => item.message));
  }
  return { created, reasons: [...new Set(reasons)], repick };
}
