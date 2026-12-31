// 内置浏览器（仅 Android）。只由 App.tsx 引入；App Store 版的模块图里没有它，由 build-ui.ts 核对。
import { bridge, launch, native, onHost } from "../../bridge";
import { browserAvailable, provideBrowser, registerRoute, setBrowserAvailable } from "../../shell";
import { logFailure } from "../../store/log";
import { providePhonePageScripts } from "../plugins/manage/phoneScripts";
import { BrowserPage } from "./BrowserPage";
import { enterExtensions, installExtensions } from "./extensions";
import { registerLibrary } from "./library";
import { receiveDownload, registerMedia } from "./media";
import { ScriptsControl } from "./scripts/controls";
import { revoke } from "./scripts/sync";
import { openBrowser, pageClosed } from "./tabs";

declare module "../../shell/routes" {
  interface Routes {
    /** 内置浏览器；从 `openInBrowser` 进入。 */
    browser: NoParams;
  }
}

export function registerBrowser(): void {
  if (launch.platform !== "android" || launch.surface !== "main") return;
  registerRoute("browser", BrowserPage, { cover: true });
  registerLibrary(browserAvailable);
  registerMedia();
  installExtensions();
  providePhonePageScripts({ Control: ScriptsControl, forget: revoke });
  provideBrowser((url, external) => {
    enterExtensions();
    openBrowser(url, external);
  });
  onHost("browser.captured", ({ tabId, request }) => receiveDownload(tabId, request));
  onHost("browser.closed", ({ tabId, blank }) => pageClosed(tabId, blank));
  // 用户可能在系统设置里停用或装回系统 WebView。
  onHost("lifecycle", ({ visible }) => {
    if (visible) check();
  });
  check();
}

function check(): void {
  native.browser.available().then(
    ({ available }) => setBrowserAvailable(available),
    (error: unknown) => logFailure(bridge, "browser.available", error),
  );
}
