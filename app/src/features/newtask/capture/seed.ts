// 唤起请求 → 表单初值与要粘贴的文字。
import type { CaptureRequest } from "../../../bridge";
import { newTaskSources } from "../../../shell";
import { headerLines } from "../../task/rules";
import type { FormSeed } from "../form";
import { siteKey } from "../options/scoped";
import { BUILTIN_SCHEMES, clean, type IssueReason, recognize, tidy } from "../recognize";

export interface CaptureContent {
  seed: FormSeed;
  /** 建好表单之后交给 `form.paste` 的原文；`null` 时内容都在 `seed` 里。 */
  paste: string | null;
}

/** 原文里有链接，但下载不了：要让用户看到，不能只剩外壳取出的那几条。 */
const LOST: Partial<Record<IssueReason, true>> = { scheme: true, thunder: true, sendsData: true };

/**
 * 外壳只取得出普通链接，命令、迅雷链接与参数里的空格要看原文。
 * 原文认出的与外壳给的一致时用外壳的，它带着文件名与大小；不一致时以原文为准。
 */
export function captureContent(request: CaptureRequest): CaptureContent {
  const seed = seedFromCapture(request);
  const urls = seed.literal ?? [];
  const text = clean(request.text ?? "");
  if (urls.length === 0) return { seed: { ...seed, ...loginForText(seed, text) }, paste: text === "" ? null : text };

  const { entries, issues } = recognize({ text, literalUrls: new Set(urls) });
  const given = new Set(urls.map(comparable));
  const agrees =
    entries.every(({ url }) => given.has(comparable(url))) && !issues.some(({ reason }) => LOST[reason]) && tidy(text).commands.length === 0;
  if (agrees) return { seed, paste: null };

  // 外壳从别处拿到、原文里没有的链接照样留着。
  const kept = urls.filter((url) => !text.includes(url) && !comparable(text).includes(comparable(url)));
  // 表单里的链接按原文的写法，文件名与大小要记在同一种写法下。
  const written = new Map(entries.map(({ url }) => [comparable(url), url]));
  const inText = (url: string): string => written.get(comparable(url)) ?? url;
  return {
    // 登录信息记在外壳给的网址名下：原文里排在最前面的可能是别的网站。
    seed: {
      ...seed,
      text: kept.join("\n"),
      literal: kept,
      suggested: seed.suggested?.map(([url, name]) => [inText(url), name] as const),
      sizes: seed.sizes?.map(([url, size]) => [inText(url), size] as const),
      streams: seed.streams?.map(inText),
      forms: seed.forms?.map(([url, body]) => [inText(url), body] as const),
      audios: seed.audios?.map(([url, audioUrl]) => [inText(url), audioUrl] as const),
      ...loginOf(seed, urls),
    },
    paste: text,
  };
}

/** 请求信息只给 `urls` 所在的网站。 */
function loginOf({ options = {} }: FormSeed, urls: readonly string[]): Pick<FormSeed, "options" | "owned"> {
  const values = Object.fromEntries(Object.entries(options).filter(([, value]) => value !== ""));
  return { options: {}, owned: Object.keys(values).length === 0 ? [] : [{ scope: "site", urls, values }] };
}

/** 只有原文时看不出请求信息属于哪条链接：有几个网站就只给来源页所在的，没有来源页时给第一条链接的。 */
function loginForText(seed: FormSeed, text: string): Pick<FormSeed, "options" | "owned"> {
  const { entries, unexpanded } = recognize({ text, literalUrls: new Set() });
  const urls = [...entries.map((entry) => entry.url), ...unexpanded].filter((url) => BUILTIN_SCHEMES.test(url));
  if (new Set(urls.map(siteKey)).size < 2) return {};
  const owner = seed.options?.referrer || urls[0]!;
  const same = urls.filter((url) => siteKey(url) === siteKey(owner));
  return loginOf(seed, same.length > 0 ? same : [owner]);
}

/** 系统交来的网址可能编码过，或在主机名后面补了斜杠。 */
function comparable(url: string): string {
  try {
    return decodeURI(url).replace(/\/$/, "");
  } catch {
    // 有不成对的 `%`，只能按原样比较。
    return url;
  }
}

function seedFromCapture(request: CaptureRequest): FormSeed {
  const links = request.links.map((link) => ({ ...link, url: clean(link.url) }));
  const urls = links.map((link) => link.url);
  return {
    text: urls.join("\n"),
    literal: urls,
    suggested: links.flatMap(({ url, fileName }) => (fileName ? [[url, fileName] as const] : [])),
    // 带音轨的只知道画面那一份的大小，不当作整个文件的大小。
    sizes: links.flatMap(({ url, size, audioUrl }) => (size === null || audioUrl ? [] : [[url, size] as const])),
    streams: request.hlsHint ? urls : [],
    forms: typeof request.form === "string" ? urls.map((url) => [url, request.form!] as const) : [],
    audios: links.flatMap(({ url, audioUrl }) => (audioUrl ? [[url, audioUrl] as const] : [])),
    saveDir: request.saveDir,
    destination: request.suggestedTarget === null ? undefined : [request.suggestedTarget],
    options: {
      userAgent: request.userAgent ?? "",
      referrer: request.referer ?? "",
      cookies: request.cookies ?? "",
      headers: headerLines(request.headers),
    },
    files: newTaskSources().flatMap((source) => (source.fromCapture?.(request) ?? []).map((item) => ({ source: source.id, item }))),
  };
}
