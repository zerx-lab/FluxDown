// 书签、历史与浏览器设置测试的公共部分：真实的浏览器页面，偏好与清除都落到假外壳上。
import type { App } from "nsh/test";
import type { PrefValues } from "../../../../bridge";
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import { openFixture, type ScreenOptions, type Shell } from "../../../../shell/__tests__/harness";
import { inDataDir, MemoryFiles } from "../../__tests__/files";
import type { PageNavigation } from "../../component";
import { HISTORY_FILE } from "../history";
import { BOOKMARKS_KEY, describePages, type SavedPage } from "../library";

export const WEB = "id:web-page";
export const INPUT = "id:browser-address-input";
/** 第一行：回车会做的事。 */
export const GO = "id:browser-go";

const HOUR = 3_600_000;

/** 根页上的入口；null 是停在根页。 */
export type Entry = "打开浏览器" | "打开网页" | "打开无痕" | "打开设置" | null;

export interface LibraryOptions {
  prefs?: PrefValues;
  bookmarks?: readonly SavedPage[];
  visits?: readonly SavedPage[];
  screen?: ScreenOptions;
  /** 界面启动之前先安排假外壳。 */
  before?: (fake: FakeHost) => void;
}

export interface LibraryShell extends Shell {
  files: MemoryFiles;
}

export async function openLibrary(
  entry: Entry,
  { prefs, bookmarks = [], visits, screen, before }: LibraryOptions = {},
): Promise<LibraryShell> {
  const fake = createFakeHost({ params: { prefs: { ...prefs, [BOOKMARKS_KEY]: describePages(bookmarks) } } });
  const files = new MemoryFiles(visits && { [HISTORY_FILE]: describePages(visits) });
  before?.(fake);
  const shell = await openFixture(fake, "./fixtures/library.tsx", { height: 1800, modules: files.modules, ...screen });
  if (entry !== null) await press(shell.app, entry);
  return { ...shell, files };
}

export async function press(app: App, label: string): Promise<void> {
  const button = `role:button[${label}]`;
  await app.waitFor(button);
  await app.press(button);
}

/** 从新到旧，相隔一小时。 */
export const pages = (count: number, patch: (index: number) => Partial<SavedPage> = () => ({})): SavedPage[] =>
  Array.from({ length: count }, (_, index) => ({
    url: `https://site-${index}.example.com/path/${index}`,
    title: `网页 ${index}`,
    at: Date.now() - index * HOUR,
    ...patch(index),
  }));

/** 外壳报告网页载入完成。 */
export function navigate(app: App, url: string, title: string): Promise<void> {
  const page: PageNavigation = {
    url,
    title,
    loading: false,
    progress: 100,
    canGoBack: false,
    canGoForward: false,
    security: "secure",
  };
  return app.nativeEvent(WEB, "navigation", page);
}

export const shownUrl = (app: App): unknown => (app.nativeProps(WEB)?.props as { url?: unknown } | undefined)?.url;

/** 最后一次写进偏好的值；没写过时为 undefined，`null` 是删除。 */
export function savedPref(fake: FakeHost, key: string): unknown {
  return fake
    .argsOf<{ values: Record<string, unknown> }>("prefs.set")
    .filter(({ values }) => key in values)
    .at(-1)?.values[key];
}

/** 存在手机上的书签与历史的标题，按保存的次序。 */
export const savedBookmarks = (fake: FakeHost): string[] => titlesIn(savedPref(fake, BOOKMARKS_KEY));
export const savedVisits = (files: MemoryFiles): string[] => titlesIn(files.contents.get(inDataDir(HISTORY_FILE)));

const titlesIn = (text: unknown): string[] =>
  typeof text === "string" ? text.split("\n").map((line) => (JSON.parse(line) as SavedPage).title) : [];
