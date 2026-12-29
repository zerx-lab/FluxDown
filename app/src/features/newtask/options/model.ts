// 「更多选项」的取值：改过哪些、哪些只对单个链接有效、怎样写进建任务请求。
import { t } from "../../../i18n";
import {
  checksumSpec,
  type DraftOptions,
  manualProxyUrl,
  normalizeChecksum,
  type ProxyChoice,
  proxyWire,
} from "../../../shared/links";
import { isValidTaskProxyUrl } from "../../../shared/downloads";
import { parseHeaders } from "../../task/rules";

export interface Options {
  /** `null` 跟随队列或主机的默认值，0 为自动。 */
  segments: number | null;
  /** 字节 / 秒，0 为不限。 */
  limitBps: number;
  /** Unix 秒，0 为立即开始。 */
  startAt: number;
  /** 哈希，或「算法=哈希」。 */
  checksum: string;
  /** 每行一条「名称: 值」。 */
  headers: string;
  cookies: string;
  referrer: string;
  userAgent: string;
  proxy: ProxyChoice;
  proxyUrl: string;
  insecure: boolean;
  user: string;
  password: string;
  saveAuth: boolean;
}

/** 提交期间，已经打开的单选面板里每一项都停用。 */
export const lockOptions = <T extends object>(locked: boolean, options: readonly T[]): readonly (T & { disabled?: boolean })[] =>
  locked ? options.map((option) => ({ ...option, disabled: true })) : options;

export const DEFAULT_OPTIONS: Options = {
  segments: null,
  limitBps: 0,
  startAt: 0,
  checksum: "",
  headers: "",
  cookies: "",
  referrer: "",
  userAgent: "",
  proxy: "follow",
  proxyUrl: "",
  insecure: false,
  user: "",
  password: "",
  saveAuth: false,
};

export type OptionId =
  | "segments"
  | "limit"
  | "startAt"
  | "checksum"
  | "headers"
  | "cookies"
  | "referrer"
  | "userAgent"
  | "proxy"
  | "insecure"
  | "auth";

const LABELS: Record<OptionId, () => string> = {
  segments: () => t("threads"),
  limit: () => t("speedLimitTitle"),
  startAt: () => t("appNewStartTime"),
  checksum: () => t("taskChecksum"),
  headers: () => t("taskEditHeaders"),
  cookies: () => t("taskCookie"),
  referrer: () => t("infoSourcePage"),
  userAgent: () => t("taskEditUserAgent"),
  proxy: () => t("settingsCatProxy"),
  insecure: () => t("taskIgnoreTlsErrors"),
  auth: () => t("taskHttpAuth"),
};

/** 批量提交时没有这几项：它们只属于某一个文件。 */
const SINGLE_ONLY: ReadonlySet<OptionId> = new Set(["limit", "startAt", "checksum", "auth"]);

/** 有多个链接时不生效的项：建任务的请求里没有，要等任务建好再逐个写。 */
export const afterCreation = (options: Options): OptionId[] =>
  changedOptions(options, true).filter((id) => id === "limit" || id === "startAt");

export function changedOptions(options: Options, single: boolean): OptionId[] {
  const changed: Record<OptionId, boolean> = {
    segments: options.segments !== null,
    limit: options.limitBps > 0,
    startAt: options.startAt > 0,
    checksum: options.checksum.trim() !== "",
    headers: options.headers.trim() !== "",
    cookies: options.cookies.trim() !== "",
    referrer: options.referrer.trim() !== "",
    userAgent: options.userAgent.trim() !== "",
    proxy: options.proxy !== "follow",
    insecure: options.insecure,
    auth: options.user.trim() !== "",
  };
  return (Object.keys(changed) as OptionId[]).filter((id) => changed[id] && (single || !SINGLE_ONLY.has(id)));
}

/** 主机预先查询时只带网址、走自己的默认出口：改过这些，查到的就不一定是下载时拿到的。 */
const REQUEST_CONTEXT: ReadonlySet<OptionId> = new Set(["headers", "cookies", "referrer", "userAgent", "proxy", "auth"]);

export const hasRequestContext = (options: Options): boolean =>
  changedOptions(options, true).some((id) => REQUEST_CONTEXT.has(id));

export const optionNames = (ids: readonly OptionId[]): string => ids.map((id) => LABELS[id]()).join(t("appListSeparator"));

const HASH_LENGTHS: Readonly<Record<number, string>> = { 32: "md5", 40: "sha-1", 64: "sha-256", 128: "sha-512" };

/** 「算法=哈希」；只贴了哈希时按长度认算法，没填为空串，认不出时为 null。 */
export function checksumOf(raw: string): string | null {
  const text = raw.trim();
  if (text === "") return "";
  if (text.includes("=")) return normalizeChecksum(text);
  const algorithm = /^[0-9a-f]+$/i.test(text) ? HASH_LENGTHS[text.length] : undefined;
  return algorithm === undefined ? null : checksumSpec(algorithm, text.toLowerCase());
}

/** 填得不对、提交会被主机拒绝的项；写在各自的输入框下。 */
export interface OptionErrors {
  checksum: string | null;
  headers: string | null;
  proxy: string | null;
}

/** `config` 是目标主机的配置：手动代理要在那台主机上配好才能选。 */
export function optionErrors(options: Options, single: boolean, config: Readonly<Record<string, string>>): OptionErrors {
  const headers = parseHeaders(options.headers);
  return {
    checksum: single && checksumOf(options.checksum) === null ? t("appNewChecksumInvalid") : null,
    headers: "badLine" in headers ? t("appTaskHeaderBadLine", { line: headers.badLine }) : null,
    proxy: proxyError(options, config),
  };
}

function proxyError({ proxy, proxyUrl }: Options, config: Readonly<Record<string, string>>): string | null {
  if (proxy === "globalManual") return manualProxyUrl(config) === "" ? t("appNewProxyMissing") : null;
  const url = proxyUrl.trim();
  return proxy === "custom" && (url === "" || !isValidTaskProxyUrl(url)) ? t("taskEditProxyInvalid") : null;
}

export interface Placement {
  saveDir: string;
  queueId: string;
  /** 队列或主机的默认线程数。 */
  segments: number;
  startPaused: boolean;
}

/** `rename` 恒为空：改过的名字已经写在条目里。 */
export function draftOptions(options: Options, placement: Placement, config: Readonly<Record<string, string>>): DraftOptions {
  const parsed = parseHeaders(options.headers);
  return {
    saveDir: placement.saveDir,
    segments: options.segments ?? placement.segments,
    cookies: options.cookies.trim(),
    referrer: options.referrer.trim(),
    proxyUrl: proxyWire(options.proxy, manualProxyUrl(config), options.proxyUrl),
    userAgent: options.userAgent.trim(),
    queueId: placement.queueId,
    checksum: checksumOf(options.checksum) ?? "",
    ignoreTlsErrors: options.insecure,
    headers: "headers" in parsed ? parsed.headers : {},
    startPaused: placement.startPaused,
    rename: "",
    httpUser: options.user.trim(),
    httpPassword: options.password,
    saveSiteAuth: options.saveAuth,
  };
}

/** 网址里主机名之前的登录信息，到最后一个 `@` 为止：密码里可以有 `@`，令牌也常常直接写在用户名的位置。 */
const URL_LOGIN = /(:\/\/)[^\s/?#\\]*@/g;

/** 文字里的网址都去掉登录信息，用户名也不留。 */
export const withoutPasswords = (text: string): string => text.replace(URL_LOGIN, "$1");

/** 代理地址只有主机和端口，写到一半时可能还没有协议名。 */
export const proxyWithoutLogin = (url: string): string => url.replace(/^(\s*[a-z][a-z0-9+.-]*:\/\/)?.*@/i, "$1");

/** 能明文存进草稿的部分：Cookie、密码、请求头（里面常有令牌）与网址里的登录信息都不留。 */
export function storableOptions({ cookies: _, headers: __, password: ___, ...rest }: Partial<Options>): Partial<Options> {
  const stored = { ...rest };
  if (stored.proxyUrl !== undefined) stored.proxyUrl = proxyWithoutLogin(stored.proxyUrl);
  if (stored.referrer !== undefined) stored.referrer = withoutPasswords(stored.referrer);
  return stored;
}
