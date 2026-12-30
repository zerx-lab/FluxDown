// 现在能不能提交，不能时为什么。原因写在主按钮上方，用户不用猜按钮为什么是灰的。
import { type BridgeError, LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { checkRemoteSaveDir, pathExample } from "../../shared/links";
import { hostErrorText, type IntakeCheck, type IntakeProblem, linkScheme, needsPairing, newTaskSources, type Sheet } from "../../shell";
import { hosts } from "../../store";
import type { HostLink } from "../devices/link";
import { offlineDispatch } from "../remote/commands";
import { batchWith, trackBatch } from "./batch";
import { senderReason } from "./destinations";
import type { NewTaskForm } from "./form";
import { optionErrors, type Options } from "./options/model";
import { shownName } from "./results/text";
import { isSubmitting } from "./underway";

export interface Blocker {
  /** `waiting`：过一会儿自己会好，不当作错误显示。 */
  tone: "waiting" | "error";
  text: string;
  /** 缺省时只能换一个目标。 */
  remedy?: Remedy;
  /** 只影响其中几条，其余照常提交。 */
  partial?: boolean;
}

export type Remedy =
  | { kind: "retry"; retry: () => void }
  /** 要在另一个全局面板里处理，处理完再回来。 */
  | { kind: "elsewhere"; label: string; sheet: Sheet }
  /** 要在那台主机的设置里打开。 */
  | { kind: "settings"; hostId: string; page: string; focus?: string };

export const totalOf = (form: NewTaskForm): number => form.links().length + form.files().length;

/** 目标的问题：没连上、密钥失效、设备不在了，或新目录还没确认。与表单里填了什么无关。 */
export function targetBlocker(form: NewTaskForm): Blocker | null {
  const destination = form.destination();
  if (destination.kind === "devices") return deviceBlocker(form, destination.values);
  return linkBlocker(form.target, destination.hostId) ?? folderBlocker(form);
}

/** 这时提交会存到原来的目录，用户以为已经换了。 */
export function folderBlocker(form: NewTaskForm): Blocker | null {
  const destination = form.destination();
  const here = destination.kind === "host" && destination.hostId === LOCAL_HOST_ID;
  return here && form.checkingFolder() ? { tone: "waiting", text: t("appNewFolderChecking") } : null;
}

/** 同一个链接正在提交到同一个地方，或还不知道有没有添加：面板关掉再打开时，上一次可能还没有结果。 */
export function underwayBlocker(form: NewTaskForm): Blocker | null {
  // 这个面板自己正在提交时，按钮上已经有进度。
  if (form.busy()) return null;
  const destination = form.destination();
  if (destination.kind === "host") {
    const { hostId } = destination;
    for (const link of form.links()) {
      const run = batchWith(hostId, link.url);
      if (run === null && !isSubmitting([`host:${hostId}`], link.url)) continue;
      const names = { name: shownName(link, null), host: hosts.name(hostId) };
      if (run === null || run.stage.step === "running") return { tone: "waiting", text: t("appNewUnderway", names) };
      const text = t("appNewUnchecked", names);
      if (run.stage.step === "checking") return { tone: "waiting", text };
      return { tone: "waiting", text, remedy: { kind: "retry", retry: () => void trackBatch(run.id) } };
    }
    return null;
  }
  const targets = form.devices().flatMap(({ value, aliases }) => (destination.values.includes(value) ? aliases : []));
  const link = form.links().find(({ url }) => isSubmitting(targets, url));
  return link === undefined ? null : { tone: "waiting", text: t("appNewUnderwayDevice", { name: shownName(link, null) }) };
}

/** 目标主机收不了的内容，例如关掉了某种下载。连不上时配置还不知道，不判断。 */
export function contentBlocker(form: NewTaskForm): Blocker | null {
  const destination = form.destination();
  if (form.recordFlv() && !form.isEmpty() && (destination.kind !== "host" || form.links().length !== 1 || form.files().length > 0)) {
    return { tone: "error", text: t("recordHttpFlvHint") };
  }
  const config = form.defaults()?.config;
  if (destination.kind !== "host" || config === undefined) return null;
  const { hostId } = destination;
  const host = { name: hosts.name(hostId), config };
  const checks: (IntakeCheck | undefined)[] = [
    ...form.links().map(({ url }) => linkScheme(url)?.problem),
    ...form.files().map(({ source }) => newTaskSources().find((item) => item.id === source)?.problem),
  ];
  const answers = new Map([...new Set(checks)].map((check) => [check, check?.(host) ?? null] as const));
  const refused = checks.flatMap((check): readonly IntakeProblem[] => {
    const problem = answers.get(check) ?? null;
    return problem === null ? [] : [problem];
  });
  const [first] = refused;
  if (first === undefined) return null;
  const { text, page, focus } = first;
  return { tone: "error", text, remedy: { kind: "settings", hostId, page, focus }, partial: refused.length < checks.length };
}

/** 主按钮能不能按；只影响其中几条的不算。 */
export function isBlocked(form: NewTaskForm): boolean {
  if (totalOf(form) === 0 || targetBlocker(form) !== null || underwayBlocker(form) !== null) return true;
  const problem = contentBlocker(form);
  return problem !== null && problem.partial !== true;
}

/** 与一台主机的连接现在用不了的原因。 */
function linkBlocker(link: HostLink, hostId: string): Blocker | null {
  const error = link.error();
  if (error !== null) return { tone: "error", text: hostErrorText(hostId, error), remedy: remedyOf(link, hostId, error) };
  const data = link.data();
  const host = hosts.name(hostId);
  if (data === null || data.phase() === "connecting") return { tone: "waiting", text: t("appNewConnecting", { host }) };
  return data.readonly() ? { tone: "waiting", text: t("appNewReconnecting", { host }) } : null;
}

function remedyOf(link: HostLink, hostId: string, error: BridgeError): Remedy {
  if (error.code !== "unauthorized") return { kind: "retry", retry: () => link.retry() };
  const host = hosts.get(hostId);
  return needsPairing(hostId, error)
    ? {
        kind: "elsewhere",
        label: t("mobileHostRepair"),
        sheet: { name: "pairing", fingerprint: host?.linkFingerprint ?? undefined, address: host?.endpoint },
      }
    : { kind: "elsewhere", label: t("appHostChangeKey"), sheet: { name: "editHost", hostId } };
}

function deviceBlocker(form: NewTaskForm, values: readonly string[]): Blocker | null {
  // 文件只能交给主机，设备只收链接。
  if (form.files().length > 0) return { tone: "error", text: t("appNewFilesNeedHost") };
  const devices = form.devices();
  const chosen = values.flatMap((value) => devices.find((device) => device.value === value) ?? []);
  const missing = chosen.length < values.length;
  for (const sender of form.senders()) {
    // 名单里没有的设备，可能在还没连上的那台主机的名册里。
    if (sender === undefined || !(missing || chosen.some((device) => device.via === sender.hostId))) continue;
    const problem = linkBlocker(sender.link, sender.hostId);
    if (problem === null) continue;
    return problem.tone === "error" ? { ...problem, text: senderReason(sender.hostId, problem.text) } : problem;
  }
  if (missing) return { tone: "error", text: t("appNewDeviceMissing") };
  const unreachable = chosen.find((device) => offlineDispatch(device) === "blocked");
  if (unreachable !== undefined) return { tone: "error", text: t("appRemoteOffline", { device: unreachable.name }) };
  const [only] = chosen;
  const { saveDir } = form.place();
  if (values.length === 1 && only !== undefined && checkRemoteSaveDir(saveDir, only.pathStyle) !== "ok") {
    return { tone: "error", text: t("downloadToPathInvalid", { example: pathExample(only.pathStyle) }) };
  }
  return null;
}

/** 选项填得不对；返回第一处。收起「更多选项」时也要说得清。 */
export function optionBlocker(form: NewTaskForm): string | null {
  if (form.destination().kind === "devices") return null;
  const links = form.links();
  const config = form.defaults()?.config ?? {};
  // 来源相同的链接共用一份选项，只查一次。
  const checked = new Set<Options>();
  for (const link of links) {
    const options = form.optionsOf(link.url);
    if (checked.has(options)) continue;
    checked.add(options);
    const { checksum, headers, proxy } = optionErrors(options, true, config);
    if (form.recordFlv() && (options.checksum.trim() !== "" || /^[ \t]*(?:if-)?range\s*:/im.test(options.headers))) {
      return t("recordHttpFlvHint");
    }
    const reason = headers ?? proxy ?? checksum;
    if (reason !== null) return links.length === 1 ? reason : t("appNewIssueLine", { text: shownName(link, null), reason });
  }
  return null;
}
