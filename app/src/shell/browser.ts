// 打开网页。内置浏览器由它自己登记；iOS 与 App Store 版没有登记，入口不出现，网页交给系统浏览器。
import { signal, untracked } from "nsh";
import { native } from "../bridge";
import { isHttpUrl } from "../shared/links";
import type { IconName } from "../ui";
import { reasonOf } from "./reasonOf";
import { toast } from "./toast";

let open: (url?: string, external?: boolean) => void = () => {};
const available = signal(false);

/** 内置浏览器现在能不能用；为 false 时不显示它的任何入口。 */
export const browserAvailable = (): boolean => available();

/** 打开内置浏览器；不带网址时回到上次的标签页。从面板里打开时先关掉面板，否则会盖住网页。 */
export const openInBrowser = (url?: string): void => open(url);

/** 从桌面图标或其他应用的链接进入；看完链接按返回，回到原来的应用。 */
export const openFromOutside = (url: string | null): void => (url === null ? open() : open(url, true));

/** 只由 `features/browser` 调用。 */
export function provideBrowser(how: (url?: string, external?: boolean) => void): void {
  open = how;
}

/** 只由 `features/browser` 调用。 */
export const setBrowserAvailable = (now: boolean): void => available.set(now);

/** 看来源网页：有内置浏览器就在应用里打开，没有时交给系统浏览器。 */
export async function openPage(url: string): Promise<void> {
  if (untracked(available) && isHttpUrl(url)) open(url);
  else await openOutside(url);
}

/** 触发 `openPage` 的按钮用的图标：留在应用里是地球，离开应用是外链。 */
export const pageIcon = (): IconName => (available() ? "globe" : "external-link");

/** 交给系统浏览器；打不开时提示原因。 */
export async function openOutside(url: string): Promise<void> {
  try {
    await native.system.openUrl({ url });
  } catch (error) {
    toast.show({ tone: "error", text: reasonOf(error) });
  }
}
