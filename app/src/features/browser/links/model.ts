// 「本页链接」的分类、筛选与多选。
import type { BrowserPageLink } from "../../../bridge";
import type { MessageKey } from "../../../i18n";
import { compileBundled, type ResourceType } from "../../../shared/sniffing";

export type LinkKind = "video" | "audio" | "image" | "document" | "archive" | "program" | "other";

/** 筛选标签的次序与名称。 */
export const LINK_KINDS = [
  ["video", "categoryVideo"],
  ["audio", "categoryAudio"],
  ["image", "categoryImage"],
  ["document", "categoryDocument"],
  ["archive", "categoryArchive"],
  ["program", "categoryProgram"],
  ["other", "categoryOther"],
] as const satisfies readonly (readonly [LinkKind, MessageKey])[];

/** 一次最多下载这么多，与 `browser.download` 的上限一致。 */
export const MAX_PICKED = 1000;

/** 与扩展的链接面板同样归并；种子、磁力链与字幕归「其他」。 */
const KINDS: Record<ResourceType, LinkKind> = {
  video: "video",
  stream: "video",
  audio: "audio",
  image: "image",
  document: "document",
  archive: "archive",
  executable: "program",
  torrent: "other",
  magnet: "other",
  subtitle: "other",
  other: "other",
};

/** 地址看不出是什么时按元素算：图床与播放器的地址常常没有扩展名。 */
const TAG_KINDS: Partial<Record<string, LinkKind>> = { img: "image", video: "video", audio: "audio" };

export interface LinkRow {
  readonly url: string;
  /** 链接文字；没有时是文件名或地址。 */
  readonly title: string;
  readonly kind: LinkKind;
  /** 关键字在这里面找。 */
  readonly haystack: string;
}

function fileName(url: string): string {
  const segment = url.replace(/[?#].*$/, "").split("/").at(-1) ?? "";
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

export function describeLinks(links: readonly BrowserPageLink[]): LinkRow[] {
  const engine = compileBundled();
  return links.map(({ url, text, tag }) => {
    const label = text.replace(/\s+/g, " ").trim();
    const kind = KINDS[engine.classify(url)];
    return {
      url,
      title: label || (/^https?:|^ftp:/i.test(url) ? fileName(url) : "") || url,
      kind: kind === "other" ? (TAG_KINDS[tag] ?? kind) : kind,
      haystack: `${label}\n${url}`.toLowerCase(),
    };
  });
}

export function filterLinks(rows: readonly LinkRow[], kind: LinkKind | null, query: string): readonly LinkRow[] {
  const needle = query.trim().toLowerCase();
  if (kind === null && needle === "") return rows;
  return rows.filter((row) => (kind === null || row.kind === kind) && (needle === "" || row.haystack.includes(needle)));
}

/** 勾选或取消这几条；勾选到上限为止，多出的不勾。 */
export function pickLinks(picked: ReadonlySet<string>, urls: Iterable<string>, on: boolean): ReadonlySet<string> {
  const next = new Set(picked);
  for (const url of urls) {
    if (!on) next.delete(url);
    else if (next.size < MAX_PICKED) next.add(url);
    else break;
  }
  return next;
}
