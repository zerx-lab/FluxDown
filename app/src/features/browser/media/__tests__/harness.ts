// 资源面板、长按与接管下载测试的公共部分：打开一个网页，代外壳发来它的事件。
import type { AccessibilityNode, App } from "nsh/test";
import type { CaptureLink, CaptureRequest } from "../../../../bridge";
import { createFakeHost, sampleCapture } from "../../../../bridge/fake/host";
import { openFixture, type ScreenOptions, type Shell } from "../../../../shell/__tests__/harness";
import { MemoryFiles } from "../../__tests__/files";
import { navigate, WEB } from "../../__tests__/harness";
import type { PagePress, PageResource } from "../../component";
import { resource } from "./samples";

export const PAGE = "https://video.example.com/watch/42";
export const TITLE = "极光之夜";
export const SHEET = "id:media-sheet";

export async function openWeb(options: ScreenOptions = {}): Promise<Shell> {
  const { modules } = new MemoryFiles();
  const shell = await openFixture(createFakeHost(), "./fixtures/media.tsx", { height: 900, clock: {}, modules, ...options });
  const { app } = shell;
  await app.waitFor("role:button[打开网页]");
  await app.press("role:button[打开网页]");
  await app.waitFor(WEB);
  await navigate(app, { url: PAGE, title: TITLE });
  return shell;
}

let batches = 0;
const versions = new WeakMap<App, string>();

/** 网页脚本又发现了一批资源。 */
export function discover(app: App, added: readonly Partial<PageResource>[], reset = false): Promise<void> {
  const previousVersion = reset ? null : versions.get(app) ?? null;
  const version = String(++batches).padStart(19, "0");
  versions.set(app, version);
  return app.nativeEvent(WEB, "resources", {
    documentId: "1", version, previousVersion, reset: previousVersion === null, added: added.map(resource),
  });
}

/** 打开网页、发现这些资源，再打开资源面板。 */
export async function openResources(added: readonly Partial<PageResource>[], options?: ScreenOptions): Promise<Shell> {
  const shell = await openWeb(options);
  await discover(shell.app, added);
  await shell.app.press("id:browser-resources");
  await shell.app.waitFor(SHEET);
  return shell;
}

/** 网页触发的、要确认的下载。 */
export function webCapture(id: string, patch: Partial<CaptureRequest> = {}): CaptureRequest {
  const links: CaptureLink[] = [{ url: `https://files.example.com/${id}.zip`, fileName: `${id}.zip`, size: null }];
  return sampleCapture({ id, source: "browser", referer: PAGE, links, ...patch });
}

/** 正在看的网页触发了一个下载。 */
export const requestDownload = (app: App, id: string, patch?: Partial<CaptureRequest>): Promise<void> =>
  app.nativeEvent(WEB, "download", webCapture(id, patch));

export const longPress = (app: App, press: Partial<PagePress>): Promise<void> =>
  app.nativeEvent(WEB, "longPress", { link: null, image: null, imageInMemory: false, media: null, text: null, ...press });

/** 面板里的勾选框，从上到下：读屏名称与是否勾上。 */
export function rows(app: App): { label: string; checked: boolean }[] {
  const found: { label: string; checked: boolean }[] = [];
  const visit = (node: AccessibilityNode): void => {
    if (node.role === "checkbox") found.push({ label: node.label ?? "", checked: node.checked === "true" });
    node.children.forEach(visit);
  };
  const root = app.accessibility(SHEET);
  if (root !== null) visit(root);
  return found;
}

/** 勾选框的名称以这个开头的那一行。 */
export const row = (app: App, name: string) => rows(app).find(({ label }) => label.startsWith(name));
