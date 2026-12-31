// 规则各阶段的结果换成发给外壳的消息。纯函数，做法照扩展的 sensor 与后台。

import type { DomRuleHit } from "../../../fluxDown/page/dom-scan";
import type { CompiledRules, DomRuleEntry, Emitted } from "../../../fluxDown/rules/engine";
import { extractExtension } from "../../../fluxDown/rules/url";
import { normalizeDashManifest, parseDashJson } from "../../../fluxDown/utils/dash-manifest";
import type { ResourceType } from "../../../fluxDown/utils/resource-types";
import { groupOf, isWeb, manifestTracks, type TracksMessage } from "./tracks";

export interface ResourceMessage {
  t: "resource";
  url: string;
  mime?: string;
  size?: number;
  /** 规则给出的名字。 */
  title?: string;
  /** 规则明确给出的资源：认不出类型时外壳按文件收下。 */
  rule?: true;
}

export interface MediaMessage {
  t: "media";
  url: string;
  kind: "video" | "audio";
  width?: number;
  height?: number;
  durationMs?: number;
  protected?: boolean;
}

export interface DashMessage {
  t: "dash";
  url: string;
  segmentDirs: string[];
  width?: number;
  height?: number;
  protected: boolean;
  /** 同 `TracksMessage.members`：清单里的整文件归清单。 */
  members?: [url: string, reported: string][];
}

export type StageMessage = ResourceMessage | MediaMessage | DashMessage | TracksMessage;

export const MAX_TITLE = 256;
export const MAX_DIRS = 128;
const MAX_BODY_EMITS = 200;
const MAX_PAIRED = 32;

/** 匹配规则用的网页地址：内嵌框架取最外层来源，拿不到时退回来源页、自身。 */
export function matchPageUrl(top: boolean, location: Location, referrer: string): string {
  if (top) return location.href;
  const origins = location.ancestorOrigins;
  if (origins && origins.length > 0) return `${origins[origins.length - 1]}/`;
  return referrer || location.href;
}

/** 网页脚本看到的一个接口响应（response 阶段）；规则忽略的为 null。 */
export function responseMessage(
  rules: CompiledRules,
  url: string,
  mime: string | undefined,
  size: number | undefined,
  pageUrl: string,
): ResourceMessage | null {
  if (!isWeb(url) || rules.isIgnored(url, pageUrl, false, mime)) return null;
  const decision = rules.classifyResponse({
    url,
    pageUrl,
    resourceType: "xmlhttprequest",
    mime,
    size: size ?? 0,
    attachment: false,
  });
  if (decision.decision === "ignore") return null;
  // track 阶段：分开的音轨常被标成 video/*。
  const audio = mime !== undefined && /^video\//i.test(mime) && rules.trackKind({ url, mime, pageUrl }) === "audio";
  const message: ResourceMessage = { t: "resource", url, mime: audio ? mime.replace(/^video/i, "audio") : mime, size };
  if (decision.decision === "resource" && decision.rule.tier !== "builtin") message.rule = true;
  return message;
}

/** 外壳按地址扩展名或 MIME 认类型；地址没有扩展名时把规则给的类型带上。 */
function mimeOf(url: string, type: ResourceType | undefined): string | undefined {
  if ((type !== "video" && type !== "audio") || extractExtension(url) !== "") return undefined;
  return `${type}/mp4`;
}

/**
 * 一个元素里恰好一条音轨时配给其中的视频。几条音轨分不清哪条对哪个时不配，跨元素更不配：
 * 配错的结果是下载下来声音是别的内容。
 */
function pairedTracks(rules: CompiledRules, element: Emitted[], pageUrl: string): TracksMessage | null {
  const videos = new Map<string, Emitted>();
  const audios = new Set<string>();
  for (const emit of element) {
    if (emit.type !== "video" && emit.type !== "audio") continue;
    const kind = emit.type === "audio" ? "audio" : rules.trackKind({ url: emit.url, filename: emit.filename, pageUrl });
    if (kind === "audio") audios.add(emit.url);
    else videos.set(emit.url, emit);
  }
  const [audio] = audios;
  if (audios.size !== 1 || videos.size === 0 || videos.has(audio)) return null;
  const items = [...videos.values()].slice(0, MAX_PAIRED).map((video) => {
    const height = /^(\d{2,5})p$/i.exec(video.quality ?? "")?.[1];
    return { url: video.url, audioUrl: audio, height: height ? Number(height) : undefined };
  });
  const members = items.flatMap(({ url }): [string, string][] => [[url, url], [audio, audio]]);
  return { t: "tracks", group: groupOf(audio), items, members };
}

/** 规则提取（extract / dom）的产出，一组一个元素。 */
export function emittedMessages(rules: CompiledRules, elements: Emitted[][], pageUrl: string): StageMessage[] {
  const messages: StageMessage[] = [];
  let room = MAX_BODY_EMITS;
  for (const element of elements) {
    if (room <= 0) break;
    const web = element.filter((emit) => isWeb(emit.url)).slice(0, room);
    room -= web.length;
    const tracks = pairedTracks(rules, web, pageUrl);
    if (tracks) messages.push(tracks);
    for (const emit of web) {
      const title = emit.filename?.slice(0, MAX_TITLE);
      // 配对里的地址不单列；画质的名字仍要按地址带给外壳。
      const paired = tracks?.items.some((item) => item.url === emit.url || item.audioUrl === emit.url);
      if (paired && !(title && tracks?.items.some((item) => item.url === emit.url))) continue;
      messages.push({ t: "resource", url: emit.url, mime: mimeOf(emit.url, emit.type), title, rule: true });
    }
  }
  return messages;
}

/** body 阶段：钩子按 bodyWatch 交来的响应正文。 */
export function bodyMessages(rules: CompiledRules, url: string, text: string, pageUrl: string): StageMessage[] {
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    return [];
  }
  const messages = emittedMessages(rules, rules.bodyElements(url, pageUrl, json), pageUrl);
  for (const node of rules.manifestsFromBody(url, pageUrl, json)) {
    const manifest = parseDashJson(node, url);
    if (manifest) messages.push(...manifestTracks(manifest, url));
  }
  return messages;
}

/** dom 阶段：按命中时的规则渲染。 */
export function domMessages(
  rules: CompiledRules,
  entries: DomRuleEntry[],
  hits: DomRuleHit[],
  pageUrl: string,
): StageMessage[] {
  // 每个命中自成一组：页面上的几个元素多半是几个视频。
  const emits: Emitted[][] = [];
  for (const hit of hits) {
    const entry = entries.find((item) => item.rule.id === hit.ruleId);
    const emit = entry && rules.renderDomEmit(entry.rule, entry.emit, { value: hit.value, text: hit.text, page: pageUrl });
    if (emit) emits.push([emit]);
  }
  return emittedMessages(rules, emits, pageUrl);
}

/** 钩子认出的 DASH：有清单地址的交给引擎处理，接口 JSON 里的拆成一条条整文件。 */
export function manifestMessages(rules: CompiledRules, value: unknown, url: string, pageUrl: string): StageMessage[] {
  const manifest = normalizeDashManifest(value);
  if (!manifest || !isWeb(url) || rules.isIgnored(url, pageUrl, false)) return [];
  if (rules.classify(url) !== "stream" && !/\.mpd(?:[?#]|$)/i.test(url)) return manifestTracks(manifest, url);
  const tracks = [...manifest.video, ...manifest.audio];
  const dirs = new Set(tracks.map((track) => track.url.replace(/[?#].*$/, "").replace(/[^/]*$/, "")));
  return [
    {
      t: "dash",
      url,
      segmentDirs: [...dirs].slice(0, MAX_DIRS),
      width: manifest.video[0]?.width,
      height: manifest.video[0]?.height,
      protected: tracks.every((track) => track.protected === true),
      members: tracks.filter((track) => track.downloadable !== false).map((track): [string, string] => [track.url, url]),
    },
  ];
}
