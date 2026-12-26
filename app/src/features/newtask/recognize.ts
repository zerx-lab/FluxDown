// 输入框里的文字 → 要下载的链接，以及没有用上的文字和原因。
// 先在这里把命令和句子拆成每行一个链接，再交给 shared/links 的逐行规则（选项行、编号范围、去重）。
import {
  commandArgs,
  entryToText,
  joinContinuations,
  parseCommand,
  parseEntries,
  parseManualInput,
  type RequestHints,
  rustTrim,
  type UrlDraft,
  type UrlEntry,
} from "../../shared/links";
import { linkScheme } from "../../shell";
import { CURL_START, curlWithoutSecrets, parseCurl, readCommand } from "./curl";
import { linksIn } from "./linksIn";
import { seriesOf } from "./series";
import { unwrapThunder } from "./thunder";

/** 命令里带的、要填进「更多选项」的请求信息。 */
export interface CommandRequest {
  hints: RequestHints;
  user: string;
  password: string;
  proxy: string;
  insecure: boolean;
}

/** 一条命令：请求信息只属于它自己的链接。 */
export interface LinkCommand {
  /** `urls` 里有编号范围，只有编号不同的链接也是它的。 */
  ranged: boolean;
  urls: readonly string[];
  request: CommandRequest;
}

export type IssueReason = "noLink" | "scheme" | "sendsData" | "thunder" | "unused";

export interface LineIssue {
  /** 认不出的那一行；`unused` 时只有没用上的那一段。 */
  text: string;
  reason: IssueReason;
  /** 不支持的协议名，如 `sftp`；其余原因为空串。 */
  scheme: string;
}

export interface Recognition {
  /** 不重复、能下载的链接。 */
  entries: readonly UrlEntry[];
  /** 重复而略过的条数。 */
  repeated: number;
  issues: readonly LineIssue[];
  /** 文件名里的数字范围太大，没有展开。 */
  rangeLimitExceeded: boolean;
  /** 范围太大时输入框里的链接，没有展开；其余时候为空。 */
  unexpanded: readonly string[];
}

const COMMAND = /(?:^|\n)[ \t]*(?:\$[ \t]+)?(?:curl|aria2c)(?:\.exe)?[ \t\\^]/i;
const SCHEME = /^([a-z][a-z0-9+.-]*):(?:\/\/|\?)/i;
/** 解得开的迅雷链接已经换成真实地址，剩下的下载不了。 */
export const BUILTIN_SCHEMES = /^(?:https?|ftp):\/\//i;
/** 零宽字符与 BOM 看不见，也不属于链接。 */
const INVISIBLE = /[\u200B\u200C\u200D\u2060\uFEFF]/g;
/** 社交应用的「#话题 链接」；`# 说明` 与 `#https://…` 是注释。 */
const TOPIC = /^#(?![a-z][a-z0-9+.-]*:\/\/|magnet:\?)[\p{L}\p{N}]/iu;
/** 跟在链接下面的 aria2 选项行，如 `  out=名称`。 */
const OPTION_LINE = /^[ \t]+[a-z][a-z0-9-]*=/i;

// -- 命令与普通文字分开 --

type Part =
  | { kind: "text"; raw: string }
  /** 命令换成的链接，每行一个，带选项行。 */
  | { kind: "links"; raw: string; text: string; command: LinkCommand }
  /** 下载不了的命令；`safe` 是去掉登录信息与数据之后的写法。 */
  | { kind: "unusable"; raw: string; safe: string; reason: "noLink" | "sendsData" };

interface Parts {
  parts: Part[];
  /** 方括号属于地址本身的链接，不当成编号范围展开。 */
  literal: string[];
}

function readParts(text: string): Parts {
  if (!COMMAND.test(text)) return { parts: [{ kind: "text", raw: text }], literal: [] };
  const parts: Part[] = [];
  const literal: string[] = [];
  let plain: string[] = [];
  const add = (part: Part) => {
    if (plain.length > 0) parts.push({ kind: "text", raw: plain.join("\n") });
    plain = [];
    parts.push(part);
  };
  const addLinks = (raw: string, entries: readonly UrlEntry[], request: CommandRequest) => {
    const links = entries.map(entryToText).join("\n");
    // 请求信息按链接登记，要用编号范围展开之后的地址。范围也记下：太大没有展开，或之后改了范围，仍认得出是这条命令的。
    const expanded = parseManualInput(links, new Set(literal)).entries.map((entry) => entry.url);
    const ranges = entries.map((entry) => entry.url).filter((url) => !literal.includes(url) && seriesOf(url) !== null);
    const urls = expanded.length > 0 ? [...new Set([...expanded, ...ranges])] : entries.map((entry) => entry.url);
    add({ kind: "links", raw, text: links, command: { urls, ranged: ranges.length > 0, request } });
  };

  // 行尾的续行符在 cURL 的引号里另有含义，只替 aria2c 合并。
  const source = /aria2c/i.test(text) ? joinContinuations(text) : text;
  for (let at = 0; at <= source.length; ) {
    const newline = source.indexOf("\n", at);
    const lineEnd = newline < 0 ? source.length : newline;
    const line = source.slice(at, lineEnd);
    if (CURL_START.test(line)) {
      const { words, end } = readCommand(source, at + line.search(/curl/i));
      const raw = source.slice(at, end);
      const command = parseCurl(words);
      if (command === null || command.sendsData) {
        add({ kind: "unusable", raw, safe: curlWithoutSecrets(words), reason: command === null ? "noLink" : "sendsData" });
      } else {
        const { urls, fileName, sendsData: _, ...request } = command;
        // 命令里的地址写在引号里，可能含有平常会截断链接的字符。
        literal.push(...urls.filter((url) => !url.includes("[") && !isWhole(url)));
        addLinks(raw, urls.map((url) => ({ url, fileName: urls.length === 1 ? fileName : "", checksum: "" })), request);
      }
      at = end + 1;
      continue;
    }
    at = lineEnd + 1;
    if (commandArgs(line) === null) {
      plain.push(line);
      continue;
    }
    const command = parseCommand(rustTrim(line));
    if (command === null || command.entries.length === 0) {
      add({ kind: "unusable", raw: line, safe: /^.*?aria2c(?:\.exe)?/i.exec(line)?.[0] ?? "aria2c", reason: "noLink" });
    } else {
      literal.push(...command.entries.map((entry) => entry.url).filter((url) => url.includes("[") || !isWhole(url)));
      addLinks(line, command.entries, { hints: command.hints, user: "", password: "", proxy: "", insecure: false });
    }
  }
  if (plain.length > 0) parts.push({ kind: "text", raw: plain.join("\n") });
  return { parts, literal };
}

const isWhole = (url: string): boolean => linksIn(url).links[0] === url;

// -- 一行文字里的链接 --

interface Line {
  raw: string;
  /** 迅雷链接已经换成真实地址。 */
  links: readonly string[];
  /** 没有用上的文字。 */
  rest: readonly string[];
  /** `skip` 为空行与注释，`option` 为上一条链接的选项。 */
  kind: "skip" | "option" | "text";
  /** 整行就是一个链接，不用改写。 */
  whole: boolean;
}

function readLines(text: string, literal: ReadonlySet<string>, addLiteral: (url: string) => void): Line[] {
  let follows = false;
  return text.split("\n").map((raw): Line => {
    const line = rustTrim(raw);
    const isComment = line.startsWith("#") && !(TOPIC.test(line) && linksIn(line).links.length > 0);
    if (line === "" || isComment) return { raw, links: [], rest: [], kind: "skip", whole: false };
    if (follows && OPTION_LINE.test(raw)) return { raw, links: [], rest: [], kind: "option", whole: false };
    if (literal.has(line)) {
      follows = true;
      return { raw, links: [line], rest: [], kind: "text", whole: true };
    }
    const found = linksIn(line);
    const links = found.links.map((link) => {
      const url = unwrapThunder(link);
      if (url === null) return link;
      if (url.includes("[") || !isWhole(url)) addLiteral(url);
      return url;
    });
    follows = links.length > 0;
    return { raw, links, rest: found.rest, kind: "text", whole: links.length === 1 && links[0] === line };
  });
}

/** 把 `when` 选中的行改写成每行一个链接，其余原样。 */
function rewrite(text: string, literal: Set<string>, when: (line: Line) => boolean): string {
  return readLines(text, literal, (url) => literal.add(url))
    .flatMap((line) => (line.links.length > 0 && !line.whole && when(line) ? line.links : line.raw))
    .join("\n");
}

export const clean = (text: string): string => text.replace(INVISIBLE, "");

export interface Tidied {
  text: string;
  commands: readonly LinkCommand[];
  /** 原样使用、不按编号范围展开的链接。 */
  literal: readonly string[];
}

/**
 * 整理粘贴的内容：命令换成链接并取出请求信息，句子里的链接单独成行，迅雷链接换成真实地址。
 * 一行里还有没用上的文字时整行留着，用户要看着原文判断链接有没有取对。
 * 请求信息里可能有 Cookie 与密码，整理后它们只在「更多选项」里，不再留在文字中。
 */
export function tidy(input: string): Tidied {
  const { parts, literal: bracketed } = readParts(clean(input));
  const literal = new Set(bracketed);
  const lines = parts.map((part) => {
    if (part.kind === "text") return rewrite(part.raw, literal, (line) => line.rest.length === 0);
    return part.kind === "links" ? part.text : part.raw;
  });
  return { text: lines.join("\n"), commands: parts.flatMap((part) => (part.kind === "links" ? part.command : [])), literal: [...literal] };
}

/** 让 `urls` 里的链接各占一行，之后就能整行去掉；没有提到的行不变。 */
export function isolate({ text, literalUrls }: Pick<UrlDraft, "text" | "literalUrls">, urls: ReadonlySet<string>): UrlDraft {
  const literal = new Set(literalUrls);
  const lines = readParts(clean(text)).parts.map((part) =>
    part.kind === "text" ? rewrite(part.raw, literal, (line) => line.links.some((url) => urls.has(url))) : part.raw,
  );
  return { text: lines.join("\n"), literalUrls: literal };
}

export function recognize(draft: Pick<UrlDraft, "text" | "literalUrls">): Recognition {
  const { parts, literal } = readParts(clean(draft.text));
  const literalUrls = new Set([...draft.literalUrls, ...literal]);
  const issues: LineIssue[] = [];
  const lines: string[] = [];
  for (const part of parts) {
    if (part.kind === "links") lines.push(part.text);
    else if (part.kind === "unusable") issues.push({ text: rustTrim(part.raw), reason: part.reason, scheme: "" });
    else {
      for (const { raw, links, rest, kind } of readLines(part.raw, literalUrls, (url) => literalUrls.add(url))) {
        if (kind === "option") lines.push(raw);
        if (kind !== "text") continue;
        lines.push(...links);
        if (links.length === 0) issues.push(issueOf(rustTrim(raw)));
        else if (rest.length > 0) issues.push({ text: rest.join(" … "), reason: "unused", scheme: "" });
      }
    }
  }
  const text = lines.join("\n");
  const parsed = parseManualInput(text, literalUrls);
  const entries: UrlEntry[] = [];
  for (const entry of parsed.entries) {
    if (BUILTIN_SCHEMES.test(entry.url) || linkScheme(entry.url) !== undefined) entries.push(entry);
    else issues.push(issueOf(entry.url));
  }
  const all = parsed.rangeCount > 0 ? [] : parseEntries(text, false);
  return {
    entries,
    repeated: all.length === 0 || parsed.rangeLimitExceeded ? 0 : all.length - parsed.entries.length,
    issues,
    rangeLimitExceeded: parsed.rangeLimitExceeded,
    unexpanded: parsed.rangeLimitExceeded ? all.map((entry) => entry.url) : [],
  };
}

function issueOf(line: string): LineIssue {
  const scheme = SCHEME.exec(line)?.[1]?.toLowerCase() ?? "";
  if (scheme === "thunder") return { text: line, reason: "thunder", scheme: "" };
  // 能认的协议没有取出链接，是地址还没有写完。
  const known = scheme === "" || BUILTIN_SCHEMES.test(line);
  return { text: line, reason: known ? "noLink" : "scheme", scheme: known ? "" : scheme };
}

/** 每个非空行都是能下载的链接；自动读剪贴板时，普通文字不填。 */
export function onlyLinks(text: string): boolean {
  const { entries, issues } = recognize({ text, literalUrls: new Set() });
  return entries.length > 0 && issues.length === 0;
}

// -- 存草稿 --

/** 没用上的文字里有这些词时，可能是 `wget --header`、`fetch(...)` 等认不出的命令，带着登录信息。 */
const SECRET_WORDS = /cookie|authorization|bearer|passw|token|secret/i;
/** 命令选项，如 `-b 'sid=…'`、`--data …`；命令接在别的文字后面，或续行断开时，会落在普通文字里。 */
const COMMAND_OPTION = /(?:^|[\s"'])--?[a-z]/i;
const SECRET_OPTION = /^[ \t]+[a-z0-9-]*(?:header|cookie|user|passw|proxy|referer)[a-z0-9-]*=/i;

/** 可以明文存下来的写法；`trimmed` 表示去掉了内容。命令换成链接，不能下载的命令只留网址与方法。 */
export function withoutSecrets(input: string): { text: string; literal: readonly string[]; trimmed: boolean } {
  const { parts, literal: bracketed } = readParts(input);
  const literal = new Set(bracketed);
  let trimmed = false;
  const lines = parts.flatMap((part): string[] => {
    if (part.kind === "links") {
      const { hints, user, proxy } = part.command.request;
      trimmed ||= hints.cookie !== "" || hints.headers.length > 0 || user !== "" || proxy !== "";
      return [part.text];
    }
    if (part.kind === "unusable") {
      trimmed ||= rustTrim(part.safe) !== rustTrim(part.raw);
      return [part.safe];
    }
    return readLines(part.raw, literal, (url) => literal.add(url)).flatMap(({ raw, links, rest, kind }) => {
      const leftover = links.length === 0 ? raw : rest.join(" ");
      const secret = kind === "option" ? SECRET_OPTION.test(raw) : SECRET_WORDS.test(leftover) || COMMAND_OPTION.test(leftover);
      if (!secret) return raw;
      trimmed = true;
      return links;
    });
  });
  return { text: lines.join("\n"), literal: [...literal], trimmed };
}
