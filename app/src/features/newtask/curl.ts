// cURL 命令（浏览器开发者工具「复制为 cURL」）→ 链接与请求信息。aria2c 命令由 shared/links 处理。
// 只取影响下载的选项，其余忽略。
import { emptyHints, outFileName, type RequestHints, rustTrim, startsWithLink } from "../../shared/links";

export interface CurlCommand {
  urls: string[];
  fileName: string;
  hints: RequestHints;
  user: string;
  password: string;
  proxy: string;
  insecure: boolean;
  /** 命令要向服务器提交数据；引擎只会直接取网址，建出来的任务拿不到用户要的文件。 */
  sendsData: boolean;
}

/** 行首是不是 cURL 命令；允许从终端连提示符一起复制。 */
export const CURL_START = /^[ \t]*(?:\$[ \t]+)?curl(?:\.exe)?(?=[ \t\\^]|$)/i;

const SHORT_NAMES: Readonly<Record<string, string>> = {
  A: "--user-agent",
  b: "--cookie",
  d: "--data",
  e: "--referer",
  F: "--form",
  G: "--get",
  H: "--header",
  k: "--insecure",
  o: "--output",
  T: "--upload-file",
  u: "--user",
  x: "--proxy",
  X: "--request",
};
const SHORT_WITH_VALUE = "AbcCdDeEFHKmoPQrtTuUwxXyYz";
/** 带值的长选项里，会用到的，以及值可能长得像链接、不能当成下载地址的。 */
const LONG_WITH_VALUE: ReadonlySet<string> = new Set([
  "--cookie", "--cookie-jar", "--data", "--data-ascii", "--data-binary", "--data-raw", "--data-urlencode", "--doh-url",
  "--form", "--form-string", "--header", "--json", "--output", "--output-dir", "--preproxy", "--proxy", "--proxy-header",
  "--proxy-user", "--referer", "--request", "--resolve", "--socks4", "--socks4a", "--socks5", "--socks5-hostname",
  "--upload-file", "--url", "--user", "--user-agent",
]);
/** 由引擎自己决定的请求头：照抄会让分段下载、续传或解压出错。 */
const TRANSPORT_HEADERS: ReadonlySet<string> = new Set([
  "accept-encoding", "connection", "content-length", "content-type", "host", "if-match", "if-modified-since",
  "if-none-match", "if-range", "if-unmodified-since", "range", "te", "transfer-encoding", "upgrade",
]);

const ANSI_ESCAPES: Readonly<Record<string, string>> = { n: "\n", r: "\r", t: "\t" };

/**
 * 从 `start` 读出一条命令的全部单词；引号内可以换行，行尾的 `\`（cmd 里是 `^`）表示续行。
 * `end` 是命令之后的位置（换行符或文本末尾）。
 */
export function readCommand(text: string, start: number): { words: string[]; end: number } {
  const lineEnd = text.indexOf("\n", start);
  const cmd = /\^(?:"|\s*$)/.test(lineEnd < 0 ? text.slice(start) : text.slice(start, lineEnd));
  const words: string[] = [];
  let word: string | null = null;
  let quote = "";
  let at = start;
  const finishWord = () => {
    if (word !== null) words.push(word);
    word = null;
  };
  const add = (part: string) => {
    word = (word ?? "") + part;
  };

  while (at < text.length) {
    let char = text.charAt(at++);
    let continued = false;
    if (cmd && char === "^") {
      if (text.charAt(at) === "\r") at++;
      char = text.charAt(at++);
      continued = char === "\n";
    }
    if (quote === "") {
      if (!cmd && char === "\\") {
        if (text.charAt(at) === "\r" && text.charAt(at + 1) === "\n") at++;
        const next = text.charAt(at++);
        if (next === "\n") finishWord();
        else add(next);
      } else if (continued || char === " " || char === "\t" || char === "\r") {
        finishWord();
      } else if (char === "\n") {
        at--;
        break;
      } else if (char === '"' || (char === "'" && !cmd)) {
        quote = char;
        add("");
      } else if (char === "$" && text.charAt(at) === "'" && !cmd) {
        quote = "$";
        at++;
        add("");
      } else {
        add(char);
      }
      continue;
    }
    if (char === (quote === "$" ? "'" : quote)) {
      quote = "";
    } else if (char === "\\" && quote !== "'") {
      if (cmd && text.charAt(at) === "^") at++;
      const next = text.charAt(at++);
      if (quote === '"') {
        if (next !== "\n") add('"\\$`'.includes(next) ? next : `\\${next}`);
      } else if (next === "u" || next === "x") {
        const digits = /^[0-9a-f]+/i.exec(text.slice(at, at + (next === "u" ? 4 : 2)))?.[0] ?? "";
        at += digits.length;
        add(digits === "" ? next : String.fromCharCode(Number.parseInt(digits, 16)));
      } else {
        add(ANSI_ESCAPES[next] ?? next);
      }
    } else {
      add(char);
    }
  }
  finishWord();
  return { words, end: Math.min(at, text.length) };
}

/** 单词 → 命令；没有链接时为 null。 */
export function parseCurl(words: readonly string[]): CurlCommand | null {
  const command: CurlCommand = {
    urls: [], fileName: "", hints: emptyHints(), user: "", password: "", proxy: "", insecure: false, sendsData: false,
  };
  const data: string[] = [];
  let get = false;
  let method = "";

  const apply = (name: string, value: string) => {
    switch (name) {
      case "--url":
        if (startsWithLink(value)) command.urls.push(value);
        break;
      case "--header":
        addHeader(command.hints, value);
        break;
      case "--cookie":
        // 不含等号的是 Cookie 文件名，这里读不到。
        if (value.includes("=")) addHeader(command.hints, `cookie: ${value}`);
        break;
      case "--user-agent":
        addHeader(command.hints, `user-agent: ${value}`);
        break;
      case "--referer":
        addHeader(command.hints, `referer: ${value}`);
        break;
      case "--output":
        command.fileName = outFileName(value);
        break;
      case "--user": {
        const colon = value.indexOf(":");
        command.user = colon < 0 ? value : value.slice(0, colon);
        command.password = colon < 0 ? "" : value.slice(colon + 1);
        break;
      }
      case "--proxy":
        command.proxy = value === "" || value.includes("://") ? value : `http://${value}`;
        break;
      case "--request":
        method = value.toUpperCase();
        break;
      case "--insecure":
        command.insecure = true;
        break;
      case "--get":
        get = true;
        break;
      case "--form":
      case "--form-string":
      case "--upload-file":
        command.sendsData = true;
        break;
      default:
        if (name === "--json" || name.startsWith("--data")) data.push(value);
    }
  };

  const [, ...rest] = words;
  for (let at = 0; at < rest.length; at++) {
    const word = rest[at] ?? "";
    if (!word.startsWith("-") || word === "-") {
      if (startsWithLink(word)) command.urls.push(word);
    } else if (word.startsWith("--")) {
      apply(word, LONG_WITH_VALUE.has(word) ? (rest[++at] ?? "") : "");
    } else {
      // 短选项可以连写，带值的一个后面直接跟值：`-sSLo name`、`-XPOST`。
      for (let index = 1; index < word.length; index++) {
        const letter = word.charAt(index);
        const name = SHORT_NAMES[letter] ?? "";
        if (!SHORT_WITH_VALUE.includes(letter)) {
          apply(name, "");
          continue;
        }
        const attached = word.slice(index + 1);
        apply(name, attached === "" ? (rest[++at] ?? "") : attached);
        break;
      }
    }
  }

  const [first] = command.urls;
  if (first === undefined) return null;
  if (get && data.length > 0) command.urls[0] = `${first}${first.includes("?") ? "&" : "?"}${data.join("&")}`;
  else if (data.length > 0) command.sendsData = true;
  if (method !== "" && method !== "GET" && method !== "HEAD") command.sendsData = true;
  return command;
}

/** 只留网址、文件名和「要提交数据」这件事，写成可以再粘贴的命令。 */
export function curlWithoutSecrets(words: readonly string[]): string {
  const command = parseCurl(words);
  if (command === null) {
    const options = words.findIndex((word) => word.startsWith("-"));
    return (options < 0 ? words : words.slice(0, options)).map(quoted).join(" ");
  }
  const { urls, fileName, sendsData } = command;
  return ["curl", ...urls, ...(sendsData ? ["-X", "POST"] : []), ...(fileName === "" ? [] : ["-o", fileName])].map(quoted).join(" ");
}

const quoted = (word: string): string => (/^[\w./-]+$/.test(word) ? word : `'${word.replaceAll("'", "'\\''")}'`);

function addHeader(hints: RequestHints, raw: string): void {
  const colon = raw.indexOf(":");
  if (colon <= 0) return;
  const name = rustTrim(raw.slice(0, colon));
  const value = rustTrim(raw.slice(colon + 1));
  const key = name.toLowerCase();
  if (value === "" || TRANSPORT_HEADERS.has(key)) return;
  if (key === "cookie") {
    hints.cookie = hints.cookie === "" ? value : `${hints.cookie}; ${value}`;
  } else if (key === "user-agent") {
    hints.userAgent = value;
  } else if (key === "referer") {
    hints.referrer = value;
  } else {
    hints.headers = [...hints.headers.filter(([other]) => other.toLowerCase() !== key), [name, value]];
  }
}
