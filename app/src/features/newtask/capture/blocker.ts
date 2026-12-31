// 提交外部唤起的内容之前要不要拦一下：来源指定的目录能不能写，登录信息会不会离开这部手机。
import { signal, untracked } from "nsh";
import { type CaptureRequest, LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import { captureAllowsRemote } from "../../../shared/links";
import type { PendingCaptureDto } from "../../../shared/protocol";
import { folderName, localFolderProblem, reasonOf } from "../../../shell";
import { hosts } from "../../../store";
import { hasLoginHeader, parseHeaders } from "../../task/rules";
import { destinationName } from "../destinations";
import { type NewTaskForm, usedOptions } from "../form";
import { isPlaylistUrl } from "../lookups";
import { optionNames, type Options, withoutPasswords } from "../options/model";

export interface CaptureBlocker {
  reason: string;
  /** 用户确认后可以继续；否则要先改表单。 */
  confirm: boolean;
}

/** 没有问题时为 null。 */
export async function captureBlocker(request: CaptureRequest, form: NewTaskForm): Promise<CaptureBlocker | null> {
  const dir = untracked(() => sourceDir(request, form));
  if (dir !== null) {
    const reason = await folderProblem(request, form, dir);
    if (reason !== null) return { reason, confirm: false };
  }
  const reason = untracked(() => leavingPhone(request, form));
  return reason === null ? null : { reason, confirm: true };
}

// -- 来源指定的目录 --

/** 用户亲自选中了来源指定的那个目录的请求；外壳同时只交来一个。 */
const picked = signal<string | null>(null);

/** 来源应用指定、表单里还在用、要用户留意的目录；换过位置或目标后为 null。 */
export function sourceDir({ id, saveDir, saveDirState }: CaptureRequest, form: NewTaskForm): string | null {
  if (picked() === id || (saveDirState !== "confirm" && saveDirState !== "unwritable")) return null;
  const place = form.place();
  return form.destination().kind === "host" && place.chosen && place.saveDir === saveDir ? saveDir : null;
}

/** 用户在说明里选好的位置；选的就是原来那个时，也不用再确认。 */
export function pickDir(request: CaptureRequest, form: NewTaskForm, path: string | null): void {
  if (path === request.saveDir) picked.set(request.id);
  form.setPlace({ saveDir: path });
}

async function folderProblem({ saveDirState }: CaptureRequest, form: NewTaskForm, dir: string): Promise<string | null> {
  // 外壳把 FluxDown 自己的私有目录也归为不能写；这里不重新试写，免得绕过去。
  if (saveDirState === "unwritable") return t("appIncomingDirBlockedReason", { dir: folderName(dir) });
  // 其他主机上的路径在这部手机上无从检查，由那台主机判断。
  if (untracked(() => !staysHere(form))) return null;
  try {
    return await localFolderProblem(dir);
  } catch (error) {
    return reasonOf(error);
  }
}

// -- 登录信息 --

function staysHere(form: NewTaskForm): boolean {
  const destination = form.destination();
  return destination.kind === "host" && destination.hostId === LOCAL_HOST_ID;
}

/** 表单里带着登录信息；用户清掉之后不再算。 */
export function carriesLogin(form: NewTaskForm): boolean {
  return optionsInUse(form).some(({ cookies, headers }) => cookies.trim() !== "" || hasLoginHeader(headers)) || linksHavePassword(form);
}

/** 各个链接实际使用的选项；面板上有多个链接时，`form.options()` 只有它们共用的部分。 */
const optionsInUse = (form: NewTaskForm): Options[] => {
  const links = form.links();
  return links.length === 0 ? [form.options()] : links.map(({ url }) => form.optionsOf(url));
};

const linksHavePassword = (form: NewTaskForm): boolean => form.links().some(({ url }) => withoutPasswords(url) !== url);

function headerNames(text: string): readonly string[] {
  const parsed = parseHeaders(text);
  return "headers" in parsed ? Object.keys(parsed.headers) : [];
}

/** 主机会收到完整的请求；设备只收到链接、文件名和保存位置。 */
function leavingPhone(request: CaptureRequest, form: NewTaskForm): string | null {
  const destination = form.destination();
  if (destination.kind === "host") {
    if (staysHere(form) || !carriesLogin(form)) return null;
    return t("appIncomingLoginToHost", { host: hosts.name(destination.hostId) });
  }
  const targets = form.devices();
  const capture = pendingCapture(request, form);
  // 「下载到」写在面板上，按下主按钮就是选定了它。
  const refused = targets.some((target) => destination.values.includes(target.value) && !captureAllowsRemote(capture, target, targets, true));
  const device = destinationName(destination, targets);
  // 替手机发送的主机也会看到链接。
  const relays = targets.filter(({ value, via }) => destination.values.includes(value) && via !== LOCAL_HOST_ID).map(({ via }) => hosts.name(via));
  const receivers = [...new Set([...relays, device])].join(t("appListSeparator"));
  const reasons = [
    ...(refused ? lost(form, device) : []),
    ...(linksHavePassword(form) ? [t("appIncomingDevicePassword", { device: receivers })] : []),
  ];
  return reasons.length === 0 ? null : reasons.join("\n");
}

/** 发到设备时带不过去、又可能影响下载的内容。 */
function lost(form: NewTaskForm, device: string): string[] {
  const names = optionNames(
    usedOptions(form).filter((id) => id === "cookies" || id === "headers" || id === "referrer" || id === "userAgent"),
  );
  return [
    ...(names === "" ? [] : [t("appIncomingDeviceDrops", { device, names })]),
    ...(hasHiddenStream(form) ? [t("appIncomingDeviceStream", { device })] : []),
    ...(hasForm(form) ? [t("appIncomingDeviceForm", { device })] : []),
    ...(hasAudio(form) ? [t("appIncomingDeviceAudio", { device })] : []),
  ];
}

/** 来源认定是视频流、但从链接看不出来的；设备只能按链接判断。 */
const hasHiddenStream = (form: NewTaskForm): boolean => form.links().some(({ url, stream }) => stream && !isPlaylistUrl(url));

const hasForm = (form: NewTaskForm): boolean => form.links().some((link) => link.form !== null);

const hasAudio = (form: NewTaskForm): boolean => form.links().some((link) => link.audioUrl !== null);

/** `captureAllowsRemote` 收的是主机上待确认的捕获；这里按表单现在的内容填，用户清掉的项不再算。 */
function pendingCapture(request: CaptureRequest, form: NewTaskForm): PendingCaptureDto {
  const [link] = request.links;
  const used = optionsInUse(form);
  const { headers, referrer, userAgent } = link === undefined ? used[0]! : form.optionsOf(link.url);
  // 有建议的设备说明外壳已经核对过：剩下的来源页与 UA 只作参考，不带也能下载。
  const { suggestedTarget } = request;
  const names = [...(userAgent.trim() === "" ? [] : ["User-Agent"]), ...headerNames(headers)];
  return {
    transactionId: request.id,
    url: link?.url ?? "",
    fileName: link?.fileName ?? "",
    createdAtUnixMs: 0,
    fileSize: 0,
    // 来源指定的目录只属于这部手机；换成设备后表单已经不用它，界面上看得见。
    saveDir: "",
    hasCookies: used.some(({ cookies }) => cookies.trim() !== ""),
    ...(suggestedTarget === null ? { referrer, headerNames: names } : { referrer: "", headerNames: [], suggestedTarget }),
    ...(hasHiddenStream(form) || hasForm(form) || hasAudio(form) ? { routingError: "captureRoutingContextRequired" } : {}),
  };
}
