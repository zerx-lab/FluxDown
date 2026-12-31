// 失败原因 → 发生了什么、现在能做什么、给哪些按钮。
// 依次看引擎的固定消息、主机附加的 [net:…] 标签、服务器答复的状态码，都没有才按关键词判断。
import { launch } from "../../bridge";
import { type MessageKey, t, translate } from "../../i18n";
import { localizeTaskError, PLUGIN_ERROR_PREFIX, taskErrorKey } from "../../shared/downloads";
import type { CardState } from "./useCard";

/** 商店版连着的主机可能提到这个版本没有的功能：主机的原文不显示，只能复制。 */
export const HOST_TEXT_HIDDEN = launch.flavor === "store";

/** 重试由页面的主按钮给出，不在这里重复。 */
export type Fix = "link" | "request" | "threads" | "space" | "folder" | "redownload" | "source";

export interface Failure {
  reason: string;
  advice: string | null;
  fixes: readonly Fix[];
  /** 主机的原文；原因里已经写全时为 null。 */
  detail: string | null;
}

interface Rule {
  reason: MessageKey;
  advice: MessageKey;
  fixes: readonly Fix[];
}

const RULES = {
  refused: { reason: "appFailRefused", advice: "appFailRefusedAdvice", fixes: ["link", "request"] },
  login: { reason: "appFailLogin", advice: "appFailLoginAdvice", fixes: ["link"] },
  challenge: { reason: "appFailChallenge", advice: "appFailChallengeAdvice", fixes: ["source", "request"] },
  gone: { reason: "appFailGone", advice: "appFailGoneAdvice", fixes: ["link"] },
  busy: { reason: "appFailBusy", advice: "appFailBusyAdvice", fixes: ["threads"] },
  server: { reason: "appFailServer", advice: "appFailServerAdvice", fixes: [] },
  space: { reason: "appFailSpace", advice: "appFailSpaceAdvice", fixes: ["space", "folder"] },
  permission: { reason: "appFailPermission", advice: "appFailPermissionAdvice", fixes: ["folder"] },
  storage: { reason: "appFailStorage", advice: "appFailStorageAdvice", fixes: ["folder"] },
  unrecorded: { reason: "appFailUnrecorded", advice: "appFailUnrecordedAdvice", fixes: ["space"] },
  checksum: { reason: "appFailChecksum", advice: "appFailChecksumAdvice", fixes: ["redownload", "link"] },
  touched: { reason: "appFailTouched", advice: "appFailTouchedAdvice", fixes: ["redownload"] },
  changed: { reason: "appFailChanged", advice: "appFailChangedAdvice", fixes: ["redownload"] },
  noSource: { reason: "appFailNoSource", advice: "appFailNoSourceAdvice", fixes: [] },
  dns: { reason: "appFailDns", advice: "appFailDnsAdvice", fixes: ["link"] },
  tls: { reason: "appFailTls", advice: "appFailTlsAdvice", fixes: ["link"] },
  cut: { reason: "appFailCut", advice: "appFailCutAdvice", fixes: ["threads"] },
  stalled: { reason: "appFailStalled", advice: "appFailStalledAdvice", fixes: [] },
  unreachable: { reason: "appFailNetwork", advice: "appFailNetworkAdvice", fixes: [] },
} satisfies Record<string, Rule>;

type Cause = keyof typeof RULES;

const CARD_RULES: Readonly<Record<Exclude<CardState, "checking" | "ok">, Rule>> = {
  missing: { reason: "appFailCard", advice: "appFailCardAdvice", fixes: ["folder"] },
  readOnly: { reason: "appFailCard", advice: "appFailCardReadOnlyAdvice", fixes: ["folder"] },
  full: RULES.space,
  locked: RULES.permission,
};

export interface Diagnosis {
  /** 判断不出时为 null。 */
  cause: Cause | null;
  /** 服务器答复的状态码。 */
  status: number | null;
}

const NET_TAG = /\s*\[net:([^\]]*)\]/;

/** 主机附加的标签只供归类，不给人看。 */
export const withoutTag = (message: string): string => message.replace(NET_TAG, "");

/** 取值见 `native/engine/src/net_failure.rs`，只增不改；没有列出的都是连不上。 */
const NET_CAUSE: Readonly<Record<string, Cause>> = {
  dns: "dns",
  tls: "tls",
  reset: "cut",
  interrupted: "cut",
  timeout: "stalled",
  stalled: "stalled",
};

/** 成品已经落盘，只是没写进主机的数据库；后面跟着数据库的错误，里面的「timed out」不是网络问题。 */
const NOT_RECORDED = "the finished download could not be recorded: ";

const LINKS = /\S*:\/\/\S*/g;

/** 响应写成「HTTP 403」「HTTP status client error (404 …)」，探测写成「ranged GET=403」，拒绝续传写成「: 403 Forbidden」。 */
const HTTP_STATUS = /(?:\b(?:HTTP|http)\b[^0-9:]{0,40}|\bGET=|(?:^|: )(?=\d{3} [A-Z][a-z]))([45]\d\d)\b/g;
const FTP_REPLY = /invalid response: \[(\d{3})\]/i;

function causeOfHttp(status: number): Cause {
  if (status === 404 || status === 410) return "gone";
  if (status === 429 || status === 503) return "busy";
  // 407 来自代理，不是网站。
  if (status === 407) return "unreachable";
  return status >= 500 || status === 408 ? "server" : "refused";
}

const FTP_CAUSE: Readonly<Record<string, Cause>> = { 421: "busy", 530: "login", 550: "gone" };

/** 旧主机没有标签，本机读写与内容错误也没有，只能看措辞。 */
const KEYWORDS: readonly (readonly [Cause, RegExp])[] = [
  ["space", /no space left|disk (?:is )?full|insufficient disk space|not enough space|quota exceeded|os error (?:28|112)\b|磁盘空间不足/i],
  // 「os error 5」在 Windows 上是拒绝访问，在其他系统上是读写出错；安卓写作「I/O error」。
  ["permission", /permission denied|operation not permitted|access is denied|read-only|os error (?:13|30)\b|(?<!(?:i\/o|input\/output) error \()os error 5\b/i],
  // 107 没有标签时是存储卡的文件系统断开，不是网络断开；启动 ffmpeg 失败的 2 是缺少程序，与保存位置无关。
  ["storage", /^(?!.*failed to run ).*\bos error (?:2|5|19|107)\b/is],
  ["checksum", /checksum mismatch/i],
  ["touched", /changed while the file was being hashed/i],
  ["changed", /file changed on server|larger true size/i],
  ["noSource", /no sources found|no peers/i],
  ["tls", /\btls\b|\bssl\b|peer certificate|certificate (?:has|verify)|handshake ?failure/i],
  ["dns", /\bdns\b|failed to lookup|name resolution|resolve host/i],
  ["stalled", /\bstalled\b|timed? ?out|took too long/i],
  ["cut", /connection (?:was )?(?:reset|closed|aborted)|broken pipe|unexpected (?:eof|end of file)|incomplete ?message|\btruncated\b/i],
  ["unreachable", /\bconnect|\bnetwork\b|unreachable|could be reached|error sending request/i],
];

function diagnose(message: string): Diagnosis {
  if (message.startsWith(NOT_RECORDED)) return { cause: "unrecorded", status: null };
  const code = NET_TAG.exec(message)?.[1];
  if (code !== undefined) return { cause: NET_CAUSE[code] ?? "unreachable", status: null };
  // 网址里的数字与单词不是错误的一部分。
  const text = message.replace(LINKS, "");
  // 试过几种请求时，以最后一次的答复为准。
  const http = [...text.matchAll(HTTP_STATUS)].at(-1)?.[1];
  if (http !== undefined) {
    const status = Number(http);
    return { cause: text.includes("bot-challenge") ? "challenge" : causeOfHttp(status), status };
  }
  const reply = FTP_REPLY.exec(text)?.[1];
  const ftp = reply === undefined ? undefined : FTP_CAUSE[reply];
  if (ftp !== undefined) return { cause: ftp, status: Number(reply) };
  return { cause: KEYWORDS.find(([, when]) => when.test(text))?.[0] ?? null, status: null };
}

const firstLine = (message: string): string => message.trim().split(/\r?\n/, 1)[0]!;

/** 引擎在插件的说明前面加的标签、插件标识与错误类型，见 `resolve.rs` 与 `plugin/runtime.rs`。 */
const PLUGIN_WRAP = /^(?:\[(?:解析)?插件\]\s*)?(?:\S+@\S+: )?(?:(?:插件运行时错误|Error): )*/;

/** 插件替网页发的请求没有成功，冒号后面是主机写的原因（`plugin/bridge.rs`），不是插件作者的话。 */
const PLUGIN_FETCH = /fetch 失败: (.*)/;

/** 去掉包装后的第一行；太长的只留开头，全文在详情里。 */
const plainWords = (message: string): string => firstLine(message).replace(PLUGIN_WRAP, "").trim().slice(0, 200);

const unknown = (fixes: readonly Fix[], detail: string | null): Failure => ({
  reason: t("appFailUnknown"),
  advice: t(HOST_TEXT_HIDDEN && detail !== null ? "appFailUnknownCopyAdvice" : "appFailUnknownAdvice"),
  fixes,
  detail,
});

const KNOWN: Readonly<Record<string, readonly Fix[]>> = {
  taskErrorPostOnlyEndpoint: ["source"],
  taskErrorPostOnlyResume: ["source"],
  taskErrorBrowserOnlyResume: ["source"],
  taskErrorBrowserHandoffSourceMissing: ["source"],
  taskErrorUnexpectedHtml: ["link", "request"],
  taskErrorHtmlChanged: ["link"],
  taskErrorUnverifiedSource: ["link"],
  taskErrorHlsReplacementInvalid: ["link"],
  taskErrorHlsReplacementTooLarge: ["link"],
};

const byRule = (rule: Rule, detail: string | null, status: number | null = null): Failure => ({
  reason: t(rule.reason, { status: status ?? "" }),
  advice: t(rule.advice),
  fixes: rule.fixes,
  detail,
});

/** 存储卡不能用时先说卡，主机报的错误只留在详情里：那多半是拔卡的后果，而且卡不恢复就无法重试。 */
export function explainFailure(errorMessage: string, card: CardState = "ok"): Failure {
  const message = withoutTag(errorMessage).trim();
  if (card === "checking") return { reason: t("appFailCardChecking"), advice: null, fixes: [], detail: null };
  if (card !== "ok") return byRule(CARD_RULES[card], message || null);
  if (message === "") return unknown([], null);
  const key = taskErrorKey(message);
  if (key !== null) {
    return { reason: localizeTaskError(translate, message), advice: null, fixes: KNOWN[key] ?? [], detail: null };
  }
  if (message.startsWith(PLUGIN_ERROR_PREFIX)) {
    const fetching = PLUGIN_FETCH.exec(firstLine(message))?.[1];
    const { cause, status } = fetching === undefined ? { cause: null, status: null } : diagnose(fetching);
    if (cause !== null) return byRule(RULES[cause], message, status);
    const words = HOST_TEXT_HIDDEN ? "" : plainWords(message);
    return words === "" ? unknown(["link"], message) : { reason: words, advice: null, fixes: ["link"], detail: message };
  }
  const { cause, status } = diagnose(errorMessage.trim());
  if (cause !== null) return byRule(RULES[cause], message, status);
  if (HOST_TEXT_HIDDEN) return unknown(["link"], message);
  const reason = plainWords(message) || t("appFailUnknown");
  return { reason, advice: t("appFailUnknownAdvice"), fixes: ["link"], detail: reason === message ? null : message };
}
