// 任务日志 → 一行文字。引擎写下的固定格式换成本地化的说法，认不出的原样显示；商店版不显示原文。
import { fmt, type MessageKey, t, translate } from "../../i18n";
import { localizeTaskError } from "../../shared/downloads";
import { TASK_STATUS, type TaskActivityDto } from "../../shared/protocol";
import { explainFailure, HOST_TEXT_HIDDEN, withoutTag } from "./failure";

type Entry = Pick<TaskActivityDto, "kind" | "message" | "status">;

export interface LogLine {
  text: string;
  tone: "default" | "warning" | "destructive";
}

export interface Node {
  name: string;
  /** 从哪里得知这个节点；网卡没有。 */
  origin: string | null;
  bytes: number;
  bytesPerSecond: number;
}

interface PathEvent {
  host: string;
  ip: string;
  reason: string;
  candidates: number;
  alive: number;
  nodes: readonly Node[];
}

const EVENT = /^CDN \S+ host=(\S*) ip=(.*?) reason=(.*?) candidates=(-?\d+) alive=(-?\d+) cap=-?\d+ auto_cap=\w+ nodes=\[(.*)\]$/;
const NODE = /^(.*)\(([^()]*)\) bytes=(\d+) bps=(\d+)$/;
const NIC = "NIC:";

function originText(origin: string): string | null {
  const [kind = "", endpoint = ""] = [origin.split(":", 1)[0], origin.slice(origin.indexOf(":") + 1)];
  if (kind === "doh") return t("detailCdnOriginDoh", { ep: endpoint });
  if (kind === "ecs") return t("detailCdnOriginEcs", { ep: endpoint });
  return kind === "sys" ? t("detailCdnOriginSys") : null;
}

function parseNode(text: string): Node | null {
  const found = NODE.exec(text);
  if (found === null) return null;
  const [, ip = "", origin = "", bytes, speed] = found;
  const name = ip === "SYS" ? t("appLogNodeSystem") : ip.startsWith(NIC) ? ip.slice(NIC.length) : ip;
  return { name, origin: originText(origin), bytes: Number(bytes), bytesPerSecond: Number(speed) };
}

function parseEvent(message: string): PathEvent | null {
  const found = EVENT.exec(message);
  if (found === null) return null;
  const [, host = "", ip = "", reason = "", candidates, alive, nodes = ""] = found;
  return {
    host,
    ip,
    reason,
    candidates: Number(candidates),
    alive: Number(alive),
    nodes: nodes.split(";").flatMap((node) => parseNode(node) ?? []),
  };
}

const NIC_OFF: Readonly<Record<string, MessageKey>> = {
  proxy: "detailNicOffProxy",
  fake_ip: "detailNicOffFakeIp",
  local_target: "detailNicOffLocalTarget",
  vpn: "detailNicOffVpn",
  primary_unknown: "detailNicOffPrimaryUnknown",
  no_extra: "detailNicOffNoExtra",
  dns: "detailNicOffDns",
};

function kickReason({ reason, candidates }: PathEvent): string {
  if (reason === "validator") return t("detailCdnKickValidator");
  if (reason === "build") return t("detailCdnKickBuild");
  return candidates > 0 ? t("detailCdnKickFail", { n: candidates }) : reason;
}

const nodeLine = (node: Node): string =>
  t("detailLogCdnSummaryNode", { ip: node.name, bytes: fmt.bytes(node.bytes), speed: fmt.bytes(node.bytesPerSecond) });

function describePath(kind: string, event: PathEvent): LogLine | null {
  const { host, ip, reason, candidates, alive, nodes } = event;
  const plain = (text: string): LogLine => ({ text, tone: "default" });
  const warning = (text: string): LogLine => ({ text, tone: "warning" });
  switch (kind) {
    case "cdn_pool":
      return plain(t("detailLogCdnPool", { host, n: nodes.filter((node) => node.origin !== null).length }));
    case "cdn_summary":
      return plain([t("detailLogCdnSummary", { host }), ...nodes.map(nodeLine)].join("\n"));
    case "cdn_kick":
      return warning(
        ip.startsWith(NIC)
          ? t("detailLogNicKick", { name: ip.slice(NIC.length), reason: kickReason(event) })
          : t("detailLogCdnKick", { ip, reason: kickReason(event) }),
      );
    case "cdn_breaker":
      return warning(t("detailLogCdnBreaker", { host }));
    case "cdn_fallback":
      return plain(reason === "error" ? t("detailLogCdnFallbackError") : t("detailLogCdnFallbackFew", { candidates, alive }));
    case "nic_links":
      return plain(t("detailLogNicLinks", { host, n: nodes.length }));
    case "nic_off":
      return plain(t("detailLogNicOff", { reason: NIC_OFF[reason] === undefined ? reason : t(NIC_OFF[reason]) }));
    default:
      return null;
  }
}

const STATUS: Readonly<Record<number, MessageKey>> = {
  [TASK_STATUS.pending]: "statusPending",
  [TASK_STATUS.downloading]: "statusDownloading",
  [TASK_STATUS.paused]: "statusPaused",
  [TASK_STATUS.completed]: "detailLogCompleted",
  [TASK_STATUS.preparing]: "statusPreparing",
};

/** 出错的原文；商店版换成归类后的原因。 */
const errorText = (message: string): string =>
  HOST_TEXT_HIDDEN ? explainFailure(message).reason : localizeTaskError(translate, withoutTag(message));

const failed = (message: string): LogLine => ({
  text: message === "" ? t("appTaskFailed") : t("detailLogFailed", { message: errorText(message) }),
  tone: "destructive",
});

const SPLIT = /^segment (\d+) split child=(\d+) range=(\d+)\.\.=(\d+)$/;

export function describeEntry({ kind, message, status }: Entry): LogLine {
  if (kind === "error" || (kind === "status" && status === TASK_STATUS.error)) return failed(message);
  if (kind === "status" && status !== null && STATUS[status] !== undefined) return { text: t(STATUS[status]), tone: "default" };
  if (kind === "retry") return { text: t("appLogRetry", { reason: errorText(message) }), tone: "warning" };
  if (kind === "journal_overflow") return { text: t("detailActivityJournalGap"), tone: "warning" };
  const split = kind === "split" ? SPLIT.exec(message) : null;
  if (split !== null) {
    const [parent = 0, child = 0, from = 0, to = 0] = split.slice(1).map(Number);
    return { text: t("appLogSplit", { parent: parent + 1, child: child + 1, size: fmt.bytes(to - from + 1) }), tone: "default" };
  }
  const event = parseEvent(message);
  const path = event === null ? null : describePath(kind, event);
  return path ?? { text: (HOST_TEXT_HIDDEN ? "" : message) || `${t("detailActivityKindUnknown")} (${kind})`, tone: "default" };
}

/** 最近一次节点统计。聚合之后又退回单节点的，没有节点可列。 */
export function latestNodes(entries: readonly Entry[]): readonly Node[] {
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    const { kind, message } = entries[index]!;
    if (kind === "cdn_breaker" || kind === "cdn_fallback") return [];
    if (kind !== "cdn_summary" && kind !== "cdn_pool" && kind !== "nic_links") continue;
    const nodes = parseEvent(message)?.nodes ?? [];
    if (nodes.length > 0) return nodes;
  }
  return [];
}

const pad = (value: number): string => String(value).padStart(2, "0");

export function clockText(timestampMs: number): string {
  const time = new Date(timestampMs);
  return [time.getHours(), time.getMinutes(), time.getSeconds()].map(pad).join(":");
}

export const dayText = (timestampMs: number): string => fmt.dateTime(Math.floor(timestampMs / 1000)).slice(0, 10);

const DAY_MS = 86_400_000;

/** 本地日期的序号，只用来判断是不是同一天。日志可能很长，不为每条生成文字。 */
export const dayNumber = (timestampMs: number, zoneOffsetMs: number): number => Math.floor((timestampMs - zoneOffsetMs) / DAY_MS);
