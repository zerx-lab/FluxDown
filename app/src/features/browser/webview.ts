// 系统 WebView 有哪些能力。查询会载入 WebView，所以进入浏览器才查；代理设置会变，每次进入都重查。
import { signal } from "nsh";
import { type BrowserFeatures, bridge, native } from "../../bridge";
import { logFailure } from "../../store/log";

const features = signal<BrowserFeatures | null>(null);

/** 查到之前为 null。 */
export const browserFeatures = (): BrowserFeatures | null => features();

export function refreshFeatures(): void {
  native.browser.features().then(
    (now) => features.set(now),
    (error: unknown) => logFailure(bridge, "browser.features", error),
  );
}
