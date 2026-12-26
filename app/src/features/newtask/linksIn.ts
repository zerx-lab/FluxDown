// 一行文字里的链接，以及剩下的文字。
// Android 与 iOS 外壳按同一组用例（`__tests__/text-links.json`）实现，改规则时三处一起改。

/** 链接到这些字符为止。路径里可以有没编码的中文字，不能有中文标点。 */
const STOPS = '<>"，。；：！？、“”‘’「」『』（）【】《》〈〉〔〕［］｛｝';
const START = /https?:\/\/|(?<![a-z0-9+.-])(?:ftp|thunder):\/\/|magnet:\?|ed2k:\/\//gi;
/**
 * 到空白、中文标点或 `quote` 为止；`,` `;` `|` 后面直接跟着另一条链接时也停，在查询串里则是参数。
 * 边取边停：先取到行尾再截断的话，几千条连着写时耗时按平方增长。
 */
const wordUntil = (quote: string): RegExp => {
  const part = `[^\\s${STOPS}${quote}?,;|]*`;
  return new RegExp(`${part}(?:[,;|](?!(?:https?|ftp|thunder|ed2k)://|magnet:\\?)${part})*(?:\\?[^\\s${STOPS}${quote}]*)?`, "iy");
};
const WORD = wordUntil("");
/** 成对包着链接的符号，如 Markdown 的 `**…**`。只有紧挨在链接前面时才算，网址自己也可以含有它们。 */
const QUOTED: Readonly<Record<string, RegExp>> = { "'": wordUntil("'"), "`": wordUntil("`"), "*": wordUntil("*") };
const WORDS = new RegExp(`[^${STOPS}]*`, "y");
/** 大小（`1.2GB`）与版本号不是扩展名，所以数字开头的只认这几种。 */
const SUFFIX = "\\.(?:7z|3gpp?|3g2|3ds|[a-z][a-z0-9]{0,7})";
/** 查询串在空格之后仍属于链接的部分：到最后一处 `&`、`=` 或扩展名所在的词为止，其余是说明文字。 */
const QUERY_PART = new RegExp(`^.*(?:(?<=\\s)[&=]\\s+\\S+|[&=]\\S*|${SUFFIX}(?=[?#]|[.,;:!?)\\]]*(?:\\s|$))\\S*)`, "is");
/** 任何一种网址的开头；`url=https://…` 是参数的值，不算。 */
const ANY_LINK = /(?<![a-z0-9+.=&?-])(?:[a-z][a-z0-9+.-]*:\/\/|magnet:\?)/i;
const BREAK = new RegExp(`[\\s${STOPS}]`);
const NEXT_LINK = /\s(?=(?:https?|ftp|thunder|ed2k):\/\/|magnet:\?)/i;
/** 文件名在 `|` 之间，可以有空格与任何标点。 */
const ED2K = /ed2k:\/\/\|file\|.*?\|\/(?:\|sources,[^|]*\|\/)?/iy;
const AUTHORITY = /^[a-z]+:\/\/[^/?#]+[/?#]/i;
const EXTENSION = new RegExp(`${SUFFIX}(?=[?#]|$)`, "i");
const TAIL = ".,;:!?，。；：！？、";
const EDGES = `${TAIL}${STOPS}()[]|'\`* \t\u3000`;
/** 「下载地址：」这样的标签说的就是后面的链接，不算没用上的文字。 */
const LABEL = /^[^\s，。；！？、,;]{1,12}[:：]$/;

export interface LinksIn {
  /** 按出现的次序；迅雷链接没有解开。 */
  links: string[];
  /** 没有用上的文字，只有标点的不算。 */
  rest: string[];
}

export function linksIn(line: string): LinksIn {
  const links: string[] = [];
  const rest: string[] = [];
  const first = line.search(/\S/);
  const lastEd2k = line.lastIndexOf("|/");
  let done = 0;
  /** 前面还有没写完的别的网址，如 `sftp://…`：这里只是它的一段。`seen` 之前的已经看过。 */
  let inside = false;
  let seen = 0;
  const isInside = (at: number): boolean => {
    const between = line.slice(seen, at);
    let start = between.length;
    while (start > 0 && !BREAK.test(between.charAt(start - 1))) start--;
    inside = (start === 0 && inside) || between.includes("://", start);
    seen = at;
    return inside;
  };
  const skip = (end: number, beforeLink: boolean) => {
    const text = line.slice(done, end).trim();
    if (/[\p{L}\p{N}]/u.test(text) && !(beforeLink && LABEL.test(text))) rest.push(stripEdges(text));
  };
  START.lastIndex = 0;
  for (let found = START.exec(line); found !== null; found = START.exec(line)) {
    const at = found.index;
    const url = isInside(at) ? "" : linkAt(line, at, at === first, at < lastEd2k);
    if (url.length <= found[0].length) continue;
    skip(at, true);
    links.push(url);
    done = at + url.length;
    seen = done;
    inside = false;
    START.lastIndex = done;
  }
  skip(line.length, false);
  return { links, rest };
}

/** `leading`：在行首，查询串与磁力名称里可以有没编码的空格。`closed`：后面还有 ed2k 的结尾。 */
function linkAt(line: string, at: number, leading: boolean, closed: boolean): string {
  const scheme = line.charAt(at).toLowerCase();
  if (scheme === "e" && closed) {
    const file = match(ED2K, line, at);
    if (file !== "") return file;
  }
  let url = match(QUOTED[line.charAt(at - 1)] ?? WORD, line, at);
  // 磁力只有名称（`dn=`）里会有空格与中文标点，没有名称时后面的就是别的文字。
  if (leading && (scheme === "e" || (scheme === "m" && /[?&]dn=/i.test(url)))) return upToNextLink(line.slice(at)).trimEnd();
  if (leading && scheme !== "m" && url.includes("?")) url += queryPart(match(WORDS, line, at + url.length));
  url = trimTail(url.trimEnd());
  return (leading && (scheme === "h" || scheme === "f") ? wholeLine(line, at, url) : null) ?? url;
}

/** 整行就是一个链接，只是文件名里有中文标点：`cut` 没有扩展名，整行才有。不是这样时为 null。 */
function wholeLine(line: string, at: number, cut: string): string | null {
  const path = AUTHORITY.exec(cut)?.[0].length;
  const text = line.slice(at).trimEnd();
  if (path === undefined || text.length === cut.length || EXTENSION.test(cut.slice(path)) || /\s/.test(text)) return null;
  // 后面还有别的链接，扩展名是那一条的。
  if (text.slice(cut.length).search(START) >= 0) return null;
  const whole = trimTail(text);
  return EXTENSION.test(whole.slice(path)) ? whole : null;
}

function queryPart(after: string): string {
  const next = after.search(ANY_LINK);
  return QUERY_PART.exec(next < 0 ? after : after.slice(0, next))?.[0] ?? "";
}

function match(pattern: RegExp, line: string, at: number): string {
  pattern.lastIndex = at;
  return pattern.exec(line)?.[0] ?? "";
}

function upToNextLink(text: string): string {
  const next = text.search(NEXT_LINK);
  return next < 0 ? text : text.slice(0, next);
}

/** 去掉末尾的标点和不成对的右括号。 */
function trimTail(url: string): string {
  const unpaired: Record<string, number> = { ")": countOf(url, ")") - countOf(url, "("), "]": countOf(url, "]") - countOf(url, "[") };
  let end = url.length;
  for (; end > 0; end--) {
    const char = url.charAt(end - 1);
    if (TAIL.includes(char)) continue;
    const extra = unpaired[char] ?? 0;
    if (extra <= 0) break;
    unpaired[char] = extra - 1;
  }
  return url.slice(0, end);
}

function countOf(text: string, char: string): number {
  let count = 0;
  for (let at = text.indexOf(char); at >= 0; at = text.indexOf(char, at + 1)) count++;
  return count;
}

function stripEdges(text: string): string {
  let start = 0;
  let end = text.length;
  while (start < end && EDGES.includes(text.charAt(start))) start++;
  while (end > start && EDGES.includes(text.charAt(end - 1))) end--;
  return text.slice(start, end);
}
