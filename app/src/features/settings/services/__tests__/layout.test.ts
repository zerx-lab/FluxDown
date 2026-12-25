import { describe, expect, test } from "nsh/test";
import { ENDPOINTS_KEY } from "../../../../shared/webhooks";
import { overflowing } from "../../../devices/__tests__/harness";
import { openService } from "./harness";

const LONG = "a-very-long-unbroken-value-0123456789-".repeat(6);
const CONFIG = {
  [ENDPOINTS_KEY]: JSON.stringify([
    { id: "e1", name: LONG, preset: "custom", url: `https://${LONG}/hook`, enabled: true, events: ["task.completed"], queueId: "", headers: { "X-Long": LONG }, bodyTemplate: LONG, signSecret: LONG, allowHttp: false, useProxy: false },
  ]),
};
const WINDOWS = [
  { width: 320, height: 640, fontScale: 1 },
  { width: 320, height: 640, fontScale: 1.6 },
  { width: 840, height: 900, fontScale: 1 },
];

for (const screen of WINDOWS) {
  describe(`${screen.width} 宽，字号 ${screen.fontScale}`, () => {
    test("三页与编辑页放得下很长的值", async () => {
      for (const [page, ready] of [
        ["webhooks", "id:webhook-toggle:e1"],
        ["api", "id:api-key-change"],
        ["maintenance", "id:maintenance-run"],
      ] as const) {
        const shell = await openService({ page, config: CONFIG, gateway: { mcpEnabled: true, jsonrpcEnabled: true, apiEnabled: true }, screen });
        await shell.app.waitFor(ready);
        expect(overflowing(shell, screen.width)).toEqual([]);
        if (page === "webhooks") {
          await shell.app.press("id:webhook-add");
          await shell.app.waitFor("id:webhook-name");
          expect(overflowing(shell, screen.width)).toEqual([]);
        }
        if (page === "api") {
          await shell.app.press(ready);
          await shell.app.waitFor("id:api-key-draft");
          expect(overflowing(shell, screen.width)).toEqual([]);
        }
      }
    });
  });
}
