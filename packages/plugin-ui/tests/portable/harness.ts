// 测试用宿主：用 `nsh/test` 的 host 桩驱动真正的入口 `portable.tsx`。
import type { App, OpenOptions } from "nsh/test";
import { open } from "nsh/test";
import type { PortableFrame, ThemeSnapshot, ViewNode } from "../../src/protocol";

export * from "./tree";

export const PNG_1X1 =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

export const LIGHT: ThemeSnapshot = { revision: 1, dark: false, tokens: {} };

interface Options {
  theme?: ThemeSnapshot;
  banner?: string | null;
  fileSizeUnits?: PortableFrame["fileSizeUnits"];
  handlers?: Record<string, unknown>;
  open?: Omit<OpenOptions, "host">;
}

export async function openPortable(tree: ViewNode, options: Options = {}): Promise<App> {
  const portable: PortableFrame = { revision: 1, tree, banner: options.banner ?? null, fileSizeUnits: options.fileSizeUnits ?? "legacy" };
  return open("../../portable.tsx", {
    width: 720,
    height: 900,
    ...options.open,
    host: {
      params: {
        mode: "portable",
        identity: "demo@demo",
        view: "main",
        taskId: null,
        locale: "zh-CN",
        theme: options.theme ?? LIGHT,
        closable: false,
        routes: [],
        privileged: false,
        portable,
      },
      handlers: {
        "portable.event": null,
        "portable.image": PNG_1X1,
        "fluxdown.openUrl": null,
        ...options.handlers,
      },
    },
  });
}

export async function frame(
  app: App,
  revision: number,
  tree: ViewNode,
  banner: string | null = null,
  fileSizeUnits: PortableFrame["fileSizeUnits"] = "legacy",
): Promise<void> {
  await app.host!.send("portable.frame", { revision, tree, banner, fileSizeUnits });
}

/** 应用发出的 `portable.event` 载荷。 */
export function events(app: App): unknown[] {
  return app
    .host!.calls()
    .filter((call) => call.name === "portable.event")
    .map((call) => call.data);
}
