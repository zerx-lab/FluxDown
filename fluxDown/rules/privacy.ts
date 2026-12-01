/**
 * 分享样例 / 测试里的地址隐私检查（纯函数，零依赖）：账号密码、像真实凭据的查询参数。
 *
 * 云端检查器（`scripts/sniff-rules/cloud-checker.ts`，在 FluxCloud 的 QuickJS 里运行）与扩展分享对话框的
 * 本地预检共用这一份，两端判定一致（本地能拦的不必发请求，也不占每小时 20 次的分享额度）。
 */

const SENSITIVE_WORDS: ReadonlySet<string> = new Set([
  "token",
  "accesstoken",
  "refreshtoken",
  "idtoken",
  "auth",
  "authorization",
  "sign",
  "signature",
  "sig",
  "key",
  "apikey",
  "secret",
  "session",
  "sessionid",
  "sid",
  "password",
  "passwd",
  "pwd",
  "ticket",
  "credential",
  "credentials",
  "cookie",
  "jwt",
  "bearer",
  // CDN 防盗链常见的整名参数
  "upsig",
  "vkey",
  "authkey",
  "accesskey",
  "hdnts",
  "hdntl",
  "hdnea",
]);

/** 单词形态的凭据名后缀：`usersig`、`wssecret`、`authtoken`、`secretkey`、`wssign` …… */
const SENSITIVE_SUFFIXES: readonly string[] = ["token", "secret", "sign", "sig", "auth", "key"];

/** 后缀之前最多这么多个字符才算「前缀 + 凭据词」；更长的多半是普通单词的一部分。 */
const MAX_PREFIX_LEN = 12;

/** 恰好以上述后缀结尾的普通单词，不是凭据名。 */
const PLAIN_WORDS: ReadonlySet<string> = new Set([
  "monkey",
  "turkey",
  "hockey",
  "jockey",
  "donkey",
  "lackey",
  "whiskey",
  "design",
  "redesign",
  "assign",
  "reassign",
  "resign",
  "consign",
  "ensign",
]);

function isSensitiveWord(word: string): boolean {
  if (SENSITIVE_WORDS.has(word)) return true;
  if (PLAIN_WORDS.has(word)) return false;
  return SENSITIVE_SUFFIXES.some(
    (suffix) => word.length > suffix.length && word.length - suffix.length <= MAX_PREFIX_LEN && word.endsWith(suffix),
  );
}

/** 参数名是否像凭据：整名、按 `_` / `-` / 驼峰分出的任一词，或单词形态的「前缀 + 凭据词」。 */
export function isSensitiveName(name: string): boolean {
  const lower = name.toLowerCase();
  if (isSensitiveWord(lower)) return true;
  const words = name
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .toLowerCase()
    .split(/[_\-]+/);
  return words.some(isSensitiveWord);
}

const PLACEHOLDER_RE = /^(?:<.*>|\{.*\}|\$\{.*\}|%[A-Za-z_]+%)$/;
const PLACEHOLDER_WORD_RE = /x{3,}|your|example|sample|dummy|placeholder|redacted|changeme|token|secret/i;
/** token 形态：base64 / base64url / hex / JWT / Akamai 风格（`~` `=` `*`）。不含 `%`：编码过的值用解码后的文本判断。 */
const TOKEN_SHAPE_RE = /^[A-Za-z0-9_.~+/=*-]+$/;

function isCredentialShaped(value: string): boolean {
  if (value === "" || PLACEHOLDER_RE.test(value) || PLACEHOLDER_WORD_RE.test(value)) return false;
  if (/^(.)\1*$/.test(value)) return false;
  if (!TOKEN_SHAPE_RE.test(value)) return false;
  return value.length >= (value.startsWith("eyJ") ? 8 : 12);
}

/**
 * 值是否像真实凭据：JWT（`eyJ` 开头）或 ≥ 12 位 token 形态；占位值放行。
 * 原文与百分号解码后的文本各判一次：`+` 是 base64 字符，不能先换成空格（否则含 `+` 的令牌会漏判）。
 */
export function looksLikeCredential(raw: string): boolean {
  if (isCredentialShaped(raw)) return true;
  try {
    const decoded = decodeURIComponent(raw);
    return decoded !== raw && isCredentialShaped(decoded);
  } catch {
    return false;
  }
}

/** 从地址的 query 与（形如 k=v 的）fragment 里取出像凭据的参数名。 */
export function sensitiveParams(url: string): string[] {
  const out: string[] = [];
  const hash = url.indexOf("#");
  const beforeHash = hash < 0 ? url : url.slice(0, hash);
  const q = beforeHash.indexOf("?");
  const parts: string[] = [];
  if (q >= 0) parts.push(beforeHash.slice(q + 1));
  if (hash >= 0 && url.slice(hash + 1).includes("=")) parts.push(url.slice(hash + 1));
  for (const part of parts) {
    for (const pair of part.split("&")) {
      const eq = pair.indexOf("=");
      if (eq <= 0) continue;
      let name = pair.slice(0, eq);
      try {
        name = decodeURIComponent(name.replace(/\+/g, " "));
      } catch {
        // 保持原文
      }
      if (isSensitiveName(name) && looksLikeCredential(pair.slice(eq + 1)) && !out.includes(name)) out.push(name);
    }
  }
  return out;
}

const USERINFO_RE = /^https?:\/\/[^/?#\s]*@/i;
const URL_IN_TEXT_RE = /https?:\/\/[^\s"'<>\\]+/gi;

export interface UrlPrivacy {
  /** 带 `user:pass@`。 */
  credentials: boolean;
  /** 像真实凭据的查询 / fragment 参数名。 */
  params: string[];
}

export function urlPrivacy(url: string): UrlPrivacy {
  return { credentials: USERINFO_RE.test(url), params: sensitiveParams(url) };
}

/** 递归扫描值里所有字符串中出现的 http(s) 地址。 */
export function scanUrls(value: unknown, visit: (url: string) => void, depth = 0): void {
  if (depth > 16) return;
  if (typeof value === "string") {
    for (const m of value.matchAll(URL_IN_TEXT_RE)) visit(m[0]);
  } else if (Array.isArray(value)) {
    for (const v of value) scanUrls(v, visit, depth + 1);
  } else if (value !== null && typeof value === "object") {
    for (const v of Object.values(value)) scanUrls(v, visit, depth + 1);
  }
}
