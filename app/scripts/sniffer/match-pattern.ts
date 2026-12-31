// Chrome match pattern 的判定，插件页面脚本的 `matches` / `excludeMatches` 用。
// 扩展里由浏览器判定；手机上脚本注入到所有网页，由运行时自己判定。

const PATTERN = /^(\*|https?|file|ftp):\/\/(\*|(?:\*\.)?[^/*:[\]]+|\[[0-9a-fA-F:.]+\])?(?::(\*|\d{1,5}))?(\/.*)$/;
const DEFAULT_PORTS: Record<string, string> = { http: "80", https: "443", ftp: "21" };

/** `*` 匹配任意一段；不用正则，再多的 `*` 也不会回溯爆炸。 */
function glob(pattern: string, text: string): boolean {
  const parts = pattern.split("*");
  if (parts.length === 1) return pattern === text;
  const first = parts[0];
  const last = parts[parts.length - 1];
  if (text.length < first.length + last.length || !text.startsWith(first) || !text.endsWith(last)) return false;
  let at = first.length;
  const end = text.length - last.length;
  for (const part of parts.slice(1, -1)) {
    const found = text.indexOf(part, at);
    if (found < 0 || found + part.length > end) return false;
    at = found + part.length;
  }
  return true;
}

const withoutDot = (host: string): string => (host.endsWith(".") ? host.slice(0, -1) : host);

export function matchesPattern(pattern: string, url: URL): boolean {
  const scheme = url.protocol.slice(0, -1);
  if (pattern === "<all_urls>") return scheme === "file" || Object.hasOwn(DEFAULT_PORTS, scheme);
  const parts = PATTERN.exec(pattern);
  if (!parts) return false;
  const [, wanted, host = "", port, path] = parts;
  if (wanted === "*" ? scheme !== "http" && scheme !== "https" : wanted !== scheme) return false;
  // 只有 file 可以不写主机。
  if (host === "" && scheme !== "file") return false;
  if (host !== "*" && host !== "") {
    const actual = withoutDot(url.hostname);
    const expected = withoutDot(host.toLowerCase());
    const wildcard = expected.startsWith("*.");
    const domain = wildcard ? expected.slice(2) : expected;
    if (actual !== domain && !(wildcard && actual.endsWith(`.${domain}`))) return false;
  }
  // 没写端口时匹配任意端口。
  if (port !== undefined && port !== "*" && port !== (url.port || DEFAULT_PORTS[scheme])) return false;
  return glob(path, url.pathname + url.search);
}

export function matchesPage(href: string, matches: readonly string[], excludeMatches: readonly string[]): boolean {
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return false;
  }
  return matches.some((p) => matchesPattern(p, url)) && !excludeMatches.some((p) => matchesPattern(p, url));
}
