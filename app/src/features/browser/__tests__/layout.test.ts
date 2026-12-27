// 小屏加大字号与平板：标题、网址超长，域名非拉丁文字时，浏览器的每个部分都不越出屏幕。
import { describe, expect, test } from "nsh/test";
import type { Shell } from "../../../shell/__tests__/harness";
import { overflowing } from "../../task/__tests__/harness";
import { navigate, openFiles, WEB } from "./harness";

const HOST = `${"very-long-subdomain.".repeat(8)}例子.中国`;
const LONG = { url: `https://${HOST}/${"a".repeat(300)}`, title: "超长标题".repeat(60), security: "insecure" } as const;

for (const { name, width, height, fontScale } of [
  { name: "小屏大字号", width: 320, height: 640, fontScale: 1.6 },
  { name: "平板", width: 840, height: 900, fontScale: 1 },
]) {
  describe(`${name}：${width} × ${height}，字号 ${fontScale}`, () => {
    const openLong = async (): Promise<Shell> => {
      const shell = await openFiles({ width, height, fontScale });
      await navigate(shell.app, LONG);
      return shell;
    };

    test("工具栏的按钮都点得到；宽屏在顶部，手机在底部", async () => {
      const shell = await openLong();
      const { app } = shell;
      expect(overflowing(shell, width)).toEqual([]);
      for (const id of ["browser-back", "browser-pill", "browser-resources", "browser-tabs", "browser-more"]) {
        const box = app.layout(`id:${id}`);
        expect(box !== null && box.x >= 0 && box.x + box.width <= width && box.width >= 44 && box.height >= 44).toBe(true);
      }
      const bar = app.layout("id:browser-bar");
      expect(bar !== null && bar.y < height / 2).toBe(width >= 720);
    });

    test("页内查找", async () => {
      const shell = await openLong();
      const { app, until } = shell;
      await app.press("id:browser-more");
      await app.press("role:menuitem[页内查找]");
      await app.waitFor("id:find-text");
      await app.type("id:find-text", "很长的查找内容".repeat(10));
      await app.nativeEvent(WEB, "findResult", { index: 1233, count: 9999 });
      await until("1234/9999");
      expect(overflowing(shell, width)).toEqual([]);
      const close = app.layout("id:find-close");
      expect(close !== null && close.width >= 44 && close.x + close.width <= width).toBe(true);
    });

    test("标签页面板：普通与无痕两组", async () => {
      const shell = await openLong();
      const { app } = shell;
      await app.press("id:browser-tabs");
      await app.press("id:tabs-new-incognito");
      await app.waitFor("id:tabs-sheet", { state: "gone" });
      await app.press("id:browser-tabs");
      await app.waitFor("id:tabs-sheet");
      expect(app.count("id:tab-row")).toBe(2);
      expect(overflowing(shell, width)).toEqual([]);
    });

    test("证书说明与展开的详情", async () => {
      const shell = await openLong();
      const { app } = shell;
      await app.nativeEvent(WEB, "error", { code: "certificate", message: "untrusted", url: LONG.url });
      await app.waitFor("id:web-problem");
      await app.press("id:web-problem >> role:button[详情]");
      await app.waitFor("id:web-proceed");
      expect(overflowing(shell, width)).toEqual([]);
    });
  });
}
