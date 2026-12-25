// 资源在列表里的写法：名称、清晰度、时长、大小与来源域名。
import type { CaptureLink } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import { siteOf } from "../address";
import type { PageResource } from "../component";
import { extensionOf, isPlaylist } from "./family";
import type { MediaItem, Source } from "./grouping";
import { chosenSource, type PageMedia } from "./resources";

export interface MediaName {
  text: string;
  /** 用的是网页标题：下载时也存成这个名字；否则由外壳从地址识别。 */
  titled: boolean;
}

/** 播放清单没有名字，不少视频的文件名只是编号：主要内容这时用网页标题，几个都用时加序号。 */
export function namesOf(page: PageMedia, title: string): ReadonlyMap<string, MediaName> {
  const names = new Map<string, MediaName>();
  let titled = 0;
  for (const item of page.items) {
    const { resource, vague } = chosenSource(page, item);
    const { url, name } = resource;
    if (name !== null && !vague) {
      names.set(item.key, { text: name, titled: false });
    } else if (item.main && title !== "") {
      titled += 1;
      names.set(item.key, { text: titled === 1 ? title : `${title} ${titled}`, titled: true });
    } else {
      names.set(item.key, { text: name ?? siteOf(url), titled: false });
    }
  }
  return names;
}

export const linkOf = ({ url, size }: Pick<PageResource, "url" | "size">, name: MediaName | undefined): CaptureLink => ({
  url,
  fileName: name?.titled ? name.text : null,
  size,
});

/** 如 `MP4`、`HLS`；认不出时为空。 */
function formatOf({ url, kind, mime }: Source["resource"]): string {
  if (kind === "hls" || kind === "dash") return kind.toUpperCase();
  const file = url.replace(/[?#].*$/, "").split("/").at(-1) ?? "";
  const extension = extensionOf(file);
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
  return joined([kindText(item, source), quality, length, sizeText(resource.size), siteOf(resource.url)]);
}

/** 画质按钮上的字。 */
export const qualityText = ({ resource, lines }: Source): string => (lines === null ? formatOf(resource) || t("categoryVideo") : `${lines}p`);

/** 画质菜单里的说明。 */
export const qualityDetail = ({ resource }: Source): string =>
  joined([formatOf(resource), isPlaylist(resource) ? t("appMediaLater") : sizeText(resource.size)]);
