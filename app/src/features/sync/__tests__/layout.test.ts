import { describe, expect, test } from "nsh/test";
import { openSync } from "./harness";

const WINDOWS = [
  { name: "小屏", width: 320, height: 2400, fontScale: 1 },
  { name: "小屏大字号", width: 320, height: 4000, fontScale: 1.6 },
  { name: "平板", width: 1024, height: 2400, fontScale: 1 },
];
const LONG = "一个名字特别长的收件渠道".repeat(6);

describe("排版", () => {
  for (const { name, ...open } of WINDOWS) {
    test(`${name}：控件不出屏幕，名称有位置显示`, async () => {
      const { app } = await openSync({
        open,
        proxySynced: false,
        push: {
          catalog: [{ kind: "email", available: true }],
          overview: {
            enabled: true,
            maxChannels: 0,
            accountEmail: "zero@example.com",
            usage: { dailyUsed: 0, dailyLimit: 0, monthlyUsed: 0, monthlyLimit: 0, dailyResetAt: "", monthlyResetAt: "" },
            channels: [{ id: "c1", kind: "email", name: LONG, enabled: true, events: [], target: `${"a".repeat(80)}@example.com`, status: "ok", createdAt: "" }],
          },
        },
      });
      const inside = (selector: string) => {
        const box = app.layout(selector);
        expect(box === undefined || box === null).toBe(false);
        expect(box!.x >= 0 && box!.x + box!.width <= open.width + 0.5).toBe(true);
        return box!;
      };
      await app.press("打开推送");
      await app.waitFor("id:push-toggle-c1");
      inside("id:push-toggle-c1");
      inside("id:push-channel-c1");
      expect(inside(`text:${LONG}`).width).toBeGreaterThan(100);

      await app.press("id:push-channel-c1");
      await app.waitFor("id:push-channel-save");
      inside("id:push-channel-save");
      inside("id:push-email-add");
    });

    test(`${name}：逐项选择在名称下方，放得下`, async () => {
      const { app } = await openSync({ open, proxySynced: false });
      await app.press("打开同步");
      await app.waitFor("id:sync-group-proxy");
      await app.press("id:sync-group-proxy");
      await app.waitFor("id:sync-prefer-submit");
      await app.press("逐项选择");
      await app.waitFor("用本机 >> nth=1");
      const side = app.layout("用本机 >> nth=1")!;
      expect(side.x >= 0 && side.x + side.width <= open.width + 0.5).toBe(true);
      expect(side.width).toBeGreaterThan(40);
    });
  }
});
