// 浏览器测试的公共部分：网页组件由外壳提供，测试里代它报告网页的状态。
import type { App } from "nsh/test";
import type { PrefValues } from "../../../bridge";
import { createFakeHost } from "../../../bridge/fake/host";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";
import type { PageNavigation } from "../component";
import { MemoryFiles } from "./files";

/** 正在看的网页。 */
export const WEB = "id:web-page";
export const HOME = "role:button[打开浏览器]";
export const FILES = "https://example.com/files";
export const NEXT = "https://example.com/next";

export interface BrowserShell extends Shell {
  files: MemoryFiles;
}

/** 从根页进入浏览器：「打开网页」直接打开 `FILES`。`prefs` 是上次留在手机上的偏好。 */
export async function enter(button: "打开浏览器" | "打开网页", options: ScreenOptions = {}, prefs?: PrefValues): Promise<BrowserShell> {
  const files = new MemoryFiles();
  const fake = createFakeHost({ params: prefs && { prefs } });
  const shell = await openFixture(fake, "./fixtures/browser.tsx", { modules: files.modules, ...options });
  await shell.app.waitFor(HOME);
  await shell.app.press(`role:button[${button}]`);
  return { ...shell, files };
}

/** 打开 `FILES` 并载入完成。 */
export async function openFiles(options: ScreenOptions = {}): Promise<BrowserShell> {
  const shell = await enter("打开网页", options);
  await shell.app.waitFor(WEB);
  await navigate(shell.app);
  return shell;
}

/** 打开网页，再由它打开第二个标签页并切过去。 */
export async function twoTabs(): Promise<BrowserShell> {
  const shell = await openFiles();
  const { app } = shell;
  await app.nativeEvent(WEB, "openTab", { url: NEXT, foreground: true });
  await app.waitUntil(() => shownUrl(app) === NEXT);
  await navigate(app, { url: NEXT, title: "第二页" });
  return shell;
}

/** 外壳报告网页的状态；没写的字段是一个载入完成、不能后退的网页。 */
export function navigate(app: App, patch: Partial<PageNavigation> = {}): Promise<void> {
  const page: PageNavigation = {
    url: FILES,
    title: "发布页",
    loading: false,
    progress: 100,
    canGoBack: false,
    canGoForward: false,
    security: "secure",
    ...patch,
  };
  return app.nativeEvent(WEB, "navigation", page);
}

/** 正在看的网页收到过的命令。 */
export const commands = (app: App): string[] => (app.nativeCommands(WEB) ?? []).map(({ name }) => name);

export const shownUrl = (app: App): unknown => (app.nativeProps(WEB)?.props as { url?: unknown } | undefined)?.url;
