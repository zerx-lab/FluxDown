// 一台主机此刻连得怎样：设备页、切换面板与主机页用同一套判断和说法。
import { type BridgeError, LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import { hosts, hostUpdate, type HostUpdateStage, session, type SessionPhase } from "../../store";
import type { StatusTone } from "../../ui";
import { hostCheck, hostInfo } from "./info";
import type { HostLink } from "./link";
import { updateRun } from "./updateRuns";

/**
 * - `connected`：正连着；`online`：刚才连得上；
 * - `mismatch`：协议版本不同，要先更新一端；
 * - `refused`：密钥失效，或配对被对方撤销；
 * - `unknown`：还没有连过。
 */
export type Connection =
  | "connected"
  | "online"
  | "connecting"
  | "reconnecting"
  | "updating"
  | "mismatch"
  | "refused"
  | "offline"
  | "failed"
  | "unknown";

const UPDATING: ReadonlySet<HostUpdateStage> = new Set(["downloading", "installing", "restarting"]);

export const isUnreachable = (error: BridgeError): boolean => error.code === "unavailable" || error.code === "timeout";

/** 内置引擎就在这部手机上，没有「离线」一说：打不开就是出错了。 */
function ofError(hostId: string, error: BridgeError | null): Connection {
  if (error === null || hostId === LOCAL_HOST_ID) return "failed";
  if (error.code === "unauthorized") return "refused";
  if (error.code === "protocolIncompatible") return "mismatch";
  return isUnreachable(error) ? "offline" : "failed";
}

function ofPhase(hostId: string, phase: SessionPhase, error: BridgeError | null): Connection {
  switch (phase) {
    case "connecting":
      return "connecting";
    case "stale":
      return "reconnecting";
    case "failed":
      return ofError(hostId, error);
    case "syncing":
    case "ready":
      return "connected";
  }
}

/** `link`：主机页自己开的连接，比上次检查的结果新。 */
export function connectionOf(hostId: string, link?: HostLink): Connection {
  // 主机重启期间会反复重开会话，先看更新的进展，再看会话。
  const update = hostUpdate.of(hostId);
  if (update?.stage === "timedOut") return "offline";
  if (update !== null) return UPDATING.has(update.stage) ? "updating" : "mismatch";
  if (updateRun(hostId) !== undefined) return "updating";
  if (session.switching() === hostId) return "connecting";

  const data = hostId === session.hostId() ? session.current().data : link?.data();
  if (data) return ofPhase(hostId, data.phase(), data.error());
  const error = link === undefined ? hosts.failure(hostId) : link.error();
  if (error !== null) return ofError(hostId, error);
  if (link !== undefined) return "connecting";
  if (hostId === LOCAL_HOST_ID) return "online";
  const check = hostCheck(hostId);
  if (check === undefined || check.at === null) return check?.running ? "connecting" : "unknown";
  return "online";
}

export const CONNECTION_TONES: Record<Connection, StatusTone> = {
  connected: "success",
  online: "success",
  connecting: "busy",
  reconnecting: "busy",
  updating: "busy",
  mismatch: "warning",
  refused: "warning",
  offline: "idle",
  failed: "warning",
  unknown: "idle",
};

export function connectionText(hostId: string, connection: Connection): string {
  switch (connection) {
    case "connected":
      return hostId === LOCAL_HOST_ID ? t("appHostPhone") : t("mobileHostConnLive");
    case "online":
      return hostId === LOCAL_HOST_ID ? t("appHostPhone") : t("mobileHostOnline");
    case "connecting":
      return t("mobileHostConnConnecting");
    case "reconnecting":
      return t("mobileHostConnStale");
    case "updating":
      return t("appHostUpdatingShort");
    case "mismatch":
      return t("appHostVersionShort");
    case "refused":
      return hosts.get(hostId)?.linkFingerprint ? t("appHostPairingLost") : t("appHostKeyExpired");
    case "offline":
      return t("mobileHostOffline");
    case "failed":
      return t("mobileHostConnFailed");
    case "unknown":
      return t("appHostNotConnected");
  }
}

/** 列表里的第二行：「已连接 · v0.9.0」。版本是最后一次连上时的。 */
export function hostLine(hostId: string): string {
  const version = hostInfo(hostId)?.version;
  const text = connectionText(hostId, connectionOf(hostId));
  return version === undefined ? text : `${text} · v${version}`;
}
