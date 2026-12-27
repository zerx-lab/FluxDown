// 窄屏、大字号、平板与长文字下，每一页都不越界。
import { describe, expect, test } from "nsh/test";
import type { LaunchParams } from "../../../../bridge";
import { overflowing } from "../../../devices/__tests__/harness";
import { available, IOS, linked, openSettings, PARENTS } from "./harness";

const LONG = "a-very-long-unbroken-value-0123456789-".repeat(4);

const WINDOWS = [
  { width: 320, fontScale: 1 },
  { width: 320, fontScale: 1.6 },
  { width: 840, fontScale: 1 },
];

const PAGES = ["general", "language", "appearance", "notify", "tasks", "files", "deviceRules", "speed", "proxy", "sites", "doctor", "maintenance", "about", "update"];

const PLATFORMS: { name: string; params: Partial<LaunchParams>; pages: string[] }[] = [
  {
    name: "安卓",
    params: {
      locale: "en",
      prefs: { "mobile.export_tree": "content://tree/x", "mobile.export_tree_label": LONG, "mobile.export_mode": "move" },
    },
    pages: [...PAGES, "capture", "export"],
  },
  { name: "iOS", params: { ...IOS, locale: "en" }, pages: PAGES },
];

for (const { name, params, pages } of PLATFORMS) {
  for (const { width, fontScale } of WINDOWS) {
    describe(`${name}，${width} 宽，字号 ${fontScale}`, () => {
      test("首页与每一页都放得下", async () => {
        const shell = await openSettings({
          params: { ...params, deviceName: LONG },
          screen: { width, fontScale },
          before: (fake) => {
            const core = fake.core();
            core.replace({
              ...core.snapshot,
              linkedDevices: [linked("aa11", LONG)],
              preferences: { revision: 2, values: { "download.capture_device_rules": `${"zip,".repeat(20)}iso=link:aa11` } },
            });
            fake.handlers["diagnostics.collect"] = () =>
              Promise.resolve({
                device: { model: LONG, os: "16", storageDir: `/storage/${LONG}`, engine: `failed:${LONG}`, linkMagnet: LONG },
                report: "report",
              });
          },
        });
        const { app, fake } = shell;
        fake.emit("export.changed", {
          items: [{ taskId: "a", name: `${LONG}.zip`, state: "failed", copied: 0, total: 0, message: LONG }],
        });
        if (name === "安卓") fake.emit("update.changed", available({ latestVersion: "10.12.13-rc.14", phase: "ready" }));
        expect(overflowing(shell, width)).toEqual([]);
        for (const page of pages) {
          const path = [...(PARENTS[page] ?? []), page];
          for (const step of path) await app.press(`id:settings-${step}`);
          expect({ page, over: overflowing(shell, width) }).toEqual({ page, over: [] });
          // 两栏时分类就在右栏，只有子页要返回。
          for (const _ of width < 700 ? path : path.slice(1)) await app.back();
        }
      });
    });
  }
}
