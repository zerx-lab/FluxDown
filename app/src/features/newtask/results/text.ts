// 识别结果里一条链接写什么：名字、大小或类型、来源站点；认不出的行为什么不能下载。
import { fmt, t } from "../../../i18n";
import type { LinkProbeResult } from "../../../shared/protocol";
import { linkScheme } from "../../../shell";
import { automaticName } from "../../task/names";
import type { FormLink } from "../formLinks";
import { isPlaylistProbe, isPlaylistUrl, isWebPage, type Lookup, probedFile } from "../lookups";
import type { LineIssue } from "../recognize";

type Probe = Lookup<LinkProbeResult> | null;

export const siteOf = (url: string): string => /^[a-z][a-z0-9+.-]*:\/\/(?:[^/?#@]*@)?([^/?#:]+)/i.exec(url)?.[1] ?? "";

/** 播放列表的字节数不是视频的大小，不显示。 */
export const isStream = (link: FormLink, probe: Probe): boolean =>
  link.stream || isPlaylistUrl(link.url) || (probe !== null && isPlaylistProbe(probe));

/** 现在会用的文件名；还不知道时为空串。`probe` 只在表单里仅此一条时有。 */
export const fileNameOf = (link: FormLink, probe: Probe): string =>
  link.fileName || automaticName(link.url, probedFile(probe)?.fileName ?? "");

/** 界面上的名字；没有文件名时用站点等代替。 */
export const shownName = (link: FormLink, probe: Probe): string =>
  fileNameOf(link, probe) || siteOf(link.url) || linkScheme(link.url)?.label() || link.url;

/** 这条链接是网页，要先打开它才找得到文件。 */
export const isPage = (link: FormLink, probe: Probe): boolean => !isStream(link, probe) && isWebPage(probe);

/** `signedIn`：请求会带上 Cookie、请求头或账号，而主机查询时没有带。 */
export function detailOf(link: FormLink, probe: Probe, signedIn: boolean): string {
  if (isPage(link, probe)) return t("appWebNotFile");
  const size = sizeOf(link, probe);
  const problem = problemOf(probe, signedIn);
  // 说明是整句话，后面不再接站点。来源已经给出大小时，没查到就不必提了。
  if (problem !== "") return size === "" ? problem : `${size} · ${problem}`;
  if (size === "" && isUnavailable(probe)) return t("newDownloadProbeUnavailable");
  return [size, siteOf(link.url)].filter((part) => part !== "").join(" · ");
}

/** 网站没有给出文件的原因；主机只问一次，结果不一定准，所以都说「可能」，也不拦着下载。说不出原因时为空串。 */
function problemOf(probe: Probe, signedIn: boolean): string {
  if (probe?.state !== "done" || probedFile(probe) !== null) return "";
  const status = probe.result.httpStatus;
  if (status === undefined) return "";
  if (status === 0) return t("appNewProbeNoSite");
  if (status === 404 || status === 410) return t("appNewProbeGone", { status });
  if (status === 401 || status === 403) return signedIn ? "" : t("appNewProbeDenied", { status });
  // 501 是网站不支持这种查询，不是出错。
  return status >= 500 && status !== 501 ? t("appNewProbeSiteError", { status }) : "";
}

/** 没有问到，或者问到的不是文件。 */
const isUnavailable = (probe: Probe): boolean => probe?.state === "failed" || (probe?.state === "done" && probedFile(probe) === null);

function sizeOf(link: FormLink, probe: Probe): string {
  if (isStream(link, probe)) return t("appNewStream");
  const scheme = linkScheme(link.url);
  if (scheme !== undefined) return scheme.label();
  const file = probedFile(probe);
  const bytes = file?.totalBytes || link.size || 0;
  if (bytes > 0) return fmt.bytes(bytes);
  if (probe?.state === "waiting") return t("newDownloadProbeChecking");
  return file === null ? "" : t("newDownloadProbeSizeUnknown");
}

export function issueText(issue: LineIssue): string {
  switch (issue.reason) {
    case "scheme":
      return t("appNewIssueScheme", { scheme: issue.scheme });
    case "sendsData":
      return t("appNewIssueData");
    case "thunder":
      return t("appNewIssueThunder");
    case "noLink":
      return t("appNewIssueNoLink");
    case "unused":
      return t("appNewIssueUnused");
  }
}
