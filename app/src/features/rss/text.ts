// 条目与订阅源的说明文字。
import { untracked } from "nsh";
import { fmt, t, translate } from "../../i18n";
import type { RssItemDto, RssSourceDto } from "../../shared/protocol";
import { RSS_ITEM_STATUS } from "../../shared/protocol";
import {
  commonStatusKey, encodeTaskState, isDirectoryProvider, rejectReasonKey, sourceDisplayName, sourceError, TASK_STATE_UNKNOWN,
} from "../../shared/rss";
import { lostRequestText, type PageHost, reasonOf } from "../../shell";
import { session, task } from "../../store";
import type { IconName, TextTone } from "../../ui";
import { clock } from "./clock";
import { itemTitle, splitEpisode, waitsForAuto } from "./model";

/** 发起之后换了主机时，写明说的是哪一台。 */
export const onHost = (host: PageHost, text: string): string =>
  untracked(() => (session.hostId() === host.hostId ? text : t("appRssOnHost", { text, host: host.name() })));

/** 命令没有成功的原因；没有收到答复时说清有没有生效。`reason` 缺省为错误本身的说明。 */
export const hostFailure = (error: unknown, host?: PageHost, reason?: string): string => {
  if (host === undefined) return reason ?? reasonOf(error);
  const name = untracked(() => host.name());
  return lostRequestText(error, name) ?? onHost(host, reason ?? reasonOf(error, name));
};

export const titleText = (item: RssItemDto): string => itemTitle(item) || t("appRssUntitled");

export function timeText(item: RssItemDto): string {
  return item.pubDate > 0 ? fmt.relative(item.pubDate, clock()) : t("appRssCollectedAt", { when: fmt.relative(item.fetchedAt, clock()) });
}

/** 「番名 · 第 02 集」；没有识别出剧集时为 `null`。 */
export function episodeText(key: string): string | null {
  const parts = splitEpisode(key);
  return parts && t("appRssEpisode", parts);
}

/** 订阅源失败的说明。目录订阅的 `lastError` 是错误码或内部说明，换成文字；网页订阅照原样给出，后面接 `help`。 */
export function failureText(source: RssSourceDto, help?: string): string {
  if (isDirectoryProvider(source.providerId)) return sourceError(translate, source);
  return help === undefined ? source.lastError : `${source.lastError}\n${help}`;
}

/** 主机的原因码换成文字；没有可说明的为 `null`。 */
function reasonText(code: string, source: RssSourceDto | undefined): string | null {
  // 目录订阅的同一个原因码指建任务失败。
  if (code === "torrent_fetch_failed") {
    return t(isDirectoryProvider(source?.providerId ?? "") ? "rssDirectoryTaskFailed" : "appRssFetchFailed");
  }
  const key = rejectReasonKey(code);
  return key && translate(key);
}

/** 第二行：来源（混排时）、大小、时间，只写有的。 */
export function metaText(item: RssItemDto, source: RssSourceDto | undefined): string {
  const parts = source === undefined ? [] : [sourceDisplayName(source)];
  if (item.enclosureLength > 0) parts.push(fmt.bytes(item.enclosureLength));
  parts.push(timeText(item));
  return parts.join(" · ");
}

export interface ItemStatus {
  text: string;
  icon: IconName;
  tone: TextTone;
}

const TASK_LOOKS: Readonly<Record<string, Omit<ItemStatus, "text">>> = {
  statusDownloading: { icon: "arrow-down-to-line", tone: "primary" },
  statusCompleted: { icon: "circle-check", tone: "success" },
  statusError: { icon: "circle-alert", tone: "destructive" },
  statusIncomplete: { icon: "circle-alert", tone: "warning" },
  statusPaused: { icon: "circle-pause", tone: "muted" },
  rssTaskMissing: { icon: "circle-dashed", tone: "muted" },
};

/** 任务表还在载入时，找不到任务不代表它被删了。 */
const tasksLoaded = (): boolean => session.phase() !== "connecting" && session.phase() !== "syncing";

/** 条目建立的任务还在；没有下载过或任务已删除时为 `false`。 */
export const hasTask = (item: RssItemDto): boolean =>
  item.status === RSS_ITEM_STATUS.downloaded && item.taskId !== "" && (task(item.taskId) !== undefined || !tasksLoaded());

/** 等用户挑选的新条目没有状态，行内的「下载」已经说明。 */
export function statusOf(item: RssItemDto, source: RssSourceDto | undefined): ItemStatus | null {
  const reason = reasonText(item.reason, source);
  switch (item.status) {
    case RSS_ITEM_STATUS.new:
      if (reason !== null) return { text: reason, icon: "triangle-alert", tone: "warning" };
      return waitsForAuto(item, source) ? { text: t("appRssWaiting"), icon: "clock", tone: "muted" } : null;
    case RSS_ITEM_STATUS.downloaded: {
      const linked = task(item.taskId);
      const state = linked === undefined ? (tasksLoaded() ? undefined : TASK_STATE_UNKNOWN) : encodeTaskState(linked.status, linked.fileMissing);
      const key = commonStatusKey(item, state === undefined ? {} : { [item.taskId]: state });
      const look = TASK_LOOKS[key] ?? { icon: "clock", tone: "muted" };
      const label = translate(key);
      const percent = linked === undefined || linked.totalBytes <= 0 ? null : Math.floor((linked.downloadedBytes / linked.totalBytes) * 100);
      return { ...look, text: key === "statusDownloading" && percent !== null ? `${label} ${percent}%` : label };
    }
    case RSS_ITEM_STATUS.filtered:
      return { text: reason ?? translate(commonStatusKey(item, {})), icon: "funnel-x", tone: "muted" };
    case RSS_ITEM_STATUS.duplicateEpisode:
      return { text: translate(commonStatusKey(item, {})), icon: "layers", tone: "muted" };
    case RSS_ITEM_STATUS.ignored: {
      const text = item.reason === "duplicate_torrent" ? t("appRssDuplicateTask") : translate(commonStatusKey(item, {}));
      return { text, icon: "eye-off", tone: "muted" };
    }
    default:
      return { text: translate(commonStatusKey(item, {})), icon: "history", tone: "muted" };
  }
}
