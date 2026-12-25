import { describe, expect, test } from "nsh/test";
import type { Shell } from "../../../../shell/__tests__/harness";
import { overflowing } from "../../../devices/__tests__/harness";
import { GO, INPUT, openLibrary, pages, press } from "./harness";

const WINDOWS = [
  { name: "小屏大字号", width: 320, height: 640, fontScale: 1.6 },
  { name: "平板", width: 840, height: 900, fontScale: 1 },
];
const LONG = "一个没有尽头的网页标题，还夹着-unbroken-latin-words-0123456789".repeat(4);
/** 超长标题与网址、没有标题、非拉丁域名、从右往左的文字、IPv6。 */
const ODD = [
  { url: `https://${"very-long-subdomain.".repeat(8)}example.com/${"a".repeat(300)}`, title: LONG },
  { url: "https://例子.中国/下载/%E6%96%87%E4%BB%B6", title: "" },
  { url: "https://مثال.إختبار/صفحة", title: "صفحة التنزيل" },
  { url: "http://[2001:db8:85a3::8a2e:370:7334]:8080/", title: "" },
];
const odd = pages(ODD.length, (index) => ODD[index]!);

for (const { name, ...screen } of WINDOWS) {
  describe(`${name}：${screen.width} × ${screen.height}，字号 ${screen.fontScale}`, () => {
    /** 没有内容超出窗口；`targets` 画出来的大小不小于 44（小号按钮另有 `hitSlop`，不在此列）。 */
    const fits = (shell: Shell, targets: readonly string[] = []) => {
      expect(overflowing(shell, screen.width)).toEqual([]);
      for (const target of targets) {
        const box = shell.app.layout(target);
        expect(box !== null && box.width >= 44 && box.height >= 44).toBe(true);
      }
    };

    test("新标签页与输入页", async () => {
      const shell = await openLibrary("打开浏览器", { screen, bookmarks: odd, visits: odd });
      const { app } = shell;
      await app.waitFor("id:browser-start");
      fits(shell, ["id:browser-start-address", `id:tile:${ODD[1]!.url}`]);

      await app.press("id:browser-start-address");
      await app.waitFor(INPUT);
      fits(shell, ["id:browser-paste", "role:button[返回]"]);
      await app.type(INPUT, `${"很长的搜索词".repeat(20)} ${"x".repeat(120)}`);
      fits(shell, [GO]);
      await app.clear(INPUT);
      await app.type(INPUT, "例子.中国");
      expect(app.texts(GO).join("")).toContain("打开例子.中国");
      await app.waitFor(`id:bookmark:${ODD[1]!.url}`);
      fits(shell);
    });

    test("什么都没有时说明用途", async () => {
      const shell = await openLibrary("打开浏览器", { screen });
      await shell.until("从网页里下载");
      fits(shell);
    });

    test("书签与历史面板、改名与撤销", async () => {
      const shell = await openLibrary("打开浏览器", { screen, bookmarks: odd, visits: odd });
      const { app, until } = shell;
      await press(app, "全部书签");
      await app.waitFor("id:library-sheet");
      fits(shell, ["id:library-clear"]);

      const more = `role:button[「${LONG}」的更多操作]`;
      await app.press(more);
      await app.waitFor("role:menuitem[重命名]");
      fits(shell);
      await app.press("role:menuitem[重命名]");
      await app.waitFor("id:library-rename-name");
      fits(shell, ["id:library-rename-save"]);
      await app.back();
      await app.waitFor("id:library-rename-name", { state: "gone" });

      await app.press(more);
      await app.waitFor("role:menuitem[删除]");
      await app.press("role:menuitem[删除]");
      await until("已删除");
      fits(shell);

      await app.press("role:radio[历史]");
      await until("今天");
      fits(shell);
    });

    test("设置页", async () => {
      const shell = await openLibrary("打开设置", { screen: { ...screen, height: 3200 } });
      await shell.until("清除所选");
      fits(shell, ["id:clear-history", "id:clear-selected"]);
    });
  });
}
