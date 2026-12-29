// 链接的地址校验与打开，规则同源码 `is_openable_url`：带主机名的绝对 http(s)。
import { host } from "nsh";

export const isOpenableUrl = (url: string): boolean => /^https?:\/\/[^/?#\s\\]+/i.test(url.trim());

export function openUrl(url: string): void {
  if (isOpenableUrl(url)) host.post("fluxdown.openUrl", { url });
}

export function checkHref(value: unknown): string {
  if (typeof value !== "string") throw new TypeError("Link.href expects one URL string");
  if (!isOpenableUrl(value)) throw new TypeError("Link.href(url) expects an absolute HTTP(S) URL with a host");
  return value;
}
