// 资源在列表里的写法：名称、清晰度、时长、大小与来源域名。
import type { CaptureLink } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import { siteOf } from "../address";
import type { PageResource } from "../component";
import { extensionOf, isPlaylist } from "./family";
import { isTrack, type MediaItem, type Source } from "./grouping";
import { chosenSource, type PageMedia } from "./resources";

export interface MediaName {
  text: string;
  /** 下载时用的文件名；null 时由外壳从地址识别。 */
  fileName: string | null;
}

const urlExtension = (url: string): string => extensionOf(url.replace(/[?#].*$/, "").split("/").at(-1) ?? "");

/** 地址里的扩展名不能当成品的扩展名时，该用哪个；带音轨的合成后是 MP4。 */
function containerOf({ url, kind, audioUrl }: Source["resource"]): string | null {
  if (audioUrl !== null) return "mp4";
  if (urlExtension(url) !== "m4s") return null;
  return kind === "audio" ? "m4a" : "mp4";
}

/** 面板只保留正在显示的这一份。单独勾选不改变名称。 */
export function createNameCache() {
  let last: (Pick<PageMedia, "items" | "chosen"> & { title: string; names: ReadonlyMap<string, MediaName> }) | undefined;
  const empty: ReadonlyMap<string, MediaName> = new Map();
  return (page: PageMedia | null, title: string): ReadonlyMap<string, MediaName> => {
    if (page === null) {
      last = undefined;
      return empty;
    }
    const { items, chosen } = page;
    if (last?.items !== items || last.chosen !== chosen || last.title !== title) {
      last = { items, chosen, title, names: namesOf(page, title) };
    }
    return last.names;
  };
}

/** 播放清单没有名字，不少视频的文件名只是编号或某一条轨的：主要内容这时用网页标题，几个都用时加序号。 */
export function namesOf(page: PageMedia, title: string): ReadonlyMap<string, MediaName> {
  const names = new Map<string, MediaName>();
  /** 视频与它的音轨各自从头编号。 */
  const titled = new Map<MediaItem["kind"], number>();
  for (const item of page.items) {
    const source = chosenSource(page, item);
    const { resource, vague } = source;
    const { url, name } = resource;
    const track = isTrack(resource);
    let text: string;
    let fromTitle = false;
    // 带音轨或分组的资源，名字只在规则或网页明说时才有（从地址推出的外壳不给），有就用它。
    if (name !== null && (track || !vague)) {
      text = name;
    } else if ((item.main || track) && title !== "") {
      const count = (titled.get(item.kind) ?? 0) + 1;
      titled.set(item.kind, count);
      text = count === 1 ? title : `${title} ${count}`;
      fromTitle = true;
    } else {
      text = name ?? siteOf(url);
    }
    const container = containerOf(resource);
    const fileName =
      container === null ? (fromTitle ? text : null) : `${text.replace(/\.(?:mp4|m4a|m4s|webm)$/i, "")}.${container}`;
    names.set(item.key, { text, fileName });
  }
  return names;
}

/** 带音轨的只知道画面那一份的大小，不当作整个文件的大小。 */
const totalSize = ({ size, audioUrl }: Pick<PageResource, "size" | "audioUrl">): number | null => (audioUrl === null ? size : null);

/** 音轨由外壳按地址补上。 */
export const linkOf = (resource: Pick<PageResource, "url" | "size" | "audioUrl">, name: MediaName | undefined): CaptureLink => ({
  url: resource.url,
  fileName: name?.fileName ?? null,
  size: totalSize(resource),
});

/** 如 `MP4`、`HLS`；认不出时为空。 */
function formatOf(resource: Source["resource"]): string {
  const { url, kind, mime } = resource;
  if (kind === "hls" || kind === "dash") return kind.toUpperCase();
  if (resource.audioUrl !== null) return "MP4";
  const extension = urlExtension(url);
  return (/^[a-z0-9]{2,4}$/.test(extension) ? extension : (/^(?:video|audio)\/([a-z0-9]{2,4})$/.exec(mime ?? "")?.[1] ?? "")).toUpperCase();
}

const sizeText = (size: number | null): string => (size === null ? "" : fmt.bytes(size));

const joined = (parts: readonly string[]): string => parts.filter((part) => part !== "").join(" · ");

function kindText(item: MediaItem, source: Source): string {
  if (isPlaylist(source.resource)) return t("appMediaStream");
  if (item.kind === "file") return formatOf(source.resource) || t("menuFile");
  return t(item.kind === "video" ? "categoryVideo" : "categoryAudio");
}

/** 第二行：类型、清晰度、时长、大小、来源域名；不知道的不写。 */
export function detailOf(item: MediaItem, source: Source): string {
  const { resource, lines } = source;
  const quality = lines === null ? "" : isPlaylist(resource) ? t("appMediaUpTo", { quality: `${lines}p` }) : `${lines}p`;
  const length = item.durationMs === null ? "" : fmt.duration(item.durationMs / 1000);
  return joined([kindText(item, source), quality, length, sizeText(totalSize(resource)), siteOf(resource.url)]);
}

/** 画质按钮上的字。 */
export const qualityText = ({ resource, lines }: Source): string => (lines === null ? formatOf(resource) || t("categoryVideo") : `${lines}p`);

/** 画质菜单里的说明。 */
export const qualityDetail = ({ resource }: Source): string =>
  joined([formatOf(resource), isPlaylist(resource) ? t("appMediaLater") : sizeText(totalSize(resource))]);
