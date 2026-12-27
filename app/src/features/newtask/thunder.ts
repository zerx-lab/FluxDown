// 迅雷链接把真实地址夹在 `AA` 与 `ZZ` 之间再做 Base64。换成真实地址，才能查到文件名、大小与重复。
// 认的协议同引擎（`native/engine/src/thunder.rs`）。

const LINK = /^thunder:\/\/([a-z0-9+/]*)/i;
const ADDRESS = /^AA\s*((?:https?:\/\/|ftp:\/\/|ed2k:\/\/|magnet:).*?)\s*ZZ$/;

/** 真实地址；不是迅雷链接或解不开时为 null。 */
export function unwrapThunder(link: string): string | null {
  const payload = LINK.exec(link)?.[1];
  return payload === undefined ? null : decode(payload);
}

function decode(payload: string): string | null {
  let bytes: string;
  try {
    bytes = atob(payload);
  } catch {
    return null;
  }
  // 每个字符是一个字节。空白与非 ASCII 按字节转义，UTF-8 与 GBK 的地址都不会变样。
  return ADDRESS.exec(bytes)?.[1]?.replace(/[^!-~]/g, escapeByte) ?? null;
}

const escapeByte = (char: string): string => `%${char.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")}`;
