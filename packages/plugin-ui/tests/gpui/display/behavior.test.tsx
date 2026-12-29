import { type App, expect, open, test } from "nsh/test";

/** `waitFor` 按整段文本匹配；这里按片段等。 */
const see = (app: App, fragment: string) => app.waitUntil(() => app.texts().join("\n").includes(fragment));

const scenario = (view: string) =>
  open("./app.tsx", {
    width: 560,
    height: 1100,
    platform: "macos",
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
      handlers: { "fluxdown.toast": null, "fluxdown.copy": null, "fluxdown.openUrl": null },
    },
  });

test("invalid arguments throw like gpui-shell", async () => {
  const app = await scenario("controls");
  const texts = app.texts().join("\n");
  for (const line of [
    "image-url:Image path must stay inside the application asset root; URLs are not accepted",
    "kbd-empty:invalid Kbd keystroke",
    "list-child:DescriptionList accepts only DescriptionItem children",
    "item-child:DescriptionItem does not accept children",
    "alert-id:Alert id must not be empty",
    "href:Link.href(url) expects an absolute HTTP(S) URL",
    "columns:DescriptionList.columns expects an integer from 1 through 10",
    "empty-slot:header(element) expects a registered EmptyHeader element",
    "tag:Tag.variant expects primary",
    "icon-path:Icon path must stay inside the application asset root",
  ])
    expect(texts).toContain(line);
  expect(texts).toContain("99+");
  expect(texts).not.toContain("you cannot see me");
});

test("links, clipboard, notification, title bar and markdown links report to the script", async () => {
  const app = await scenario("controls");
  await app.press("text:Docs link");
  await see(app, "log=link:1");
  await expect(app.press("text:Disabled link")).rejects.toThrow("disabled");
  await app.press("text:Base link");
  await see(app, "log=link:1,base-link");
  // 链接阻止冒泡：`outer` 不出现。
  expect(app.texts()).toContain("log=link:1,base-link");
  await app.press("label:Copy");
  await app.waitFor("label:Copied");
  await app.press("text:Notify");
  await app.waitFor("All changes stored");
  await app.press("label:Saved");
  await see(app, "notify-click,notify-close");
  await app.press("id:gpui-close-window");
  await see(app, "close-window");
  await app.press("text:the guide");
  await see(app, "md:https://example.com/guide");
  const posts = app.host.posts().map((post) => post.name);
  expect(posts).toContain("fluxdown.openUrl");
  expect(posts).toContain("fluxdown.copy");
});

test("message scroller state drives the list and follows the tail", async () => {
  const app = await scenario("scroller");
  await see(app, "count=40 following=true");
  await app.waitFor("row 39");
  await app.press("text:top");
  await see(app, "following=false result=true");
  await app.waitFor("row 0");
  await app.press("label:Newest");
  await see(app, "following=true");
  await app.press("text:append");
  await see(app, "count=42");
  await app.waitFor("row 41");
  await app.press("text:prepend");
  await see(app, "count=43");
  await app.press("text:splice");
  await see(app, "count=41");
  await app.press("text:bad");
  await see(app, "result=false");
});

test("fps monitor shows, embeds and hides", async () => {
  const app = await scenario("fps");
  await app.press("text:show");
  await app.waitFor("result=true");
  await app.waitFor("id:gpui-fps");
  await app.press("text:typo");
  await see(app, "unknown option `anchr` for show_fps_monitor(options)");
  await app.press("text:hide");
  await see(app, "result=true");
  await app.waitFor("id:gpui-fps", { state: "gone" });
  await app.press("text:hide");
  await see(app, "result=false");
  await app.press("text:embed");
  await see(app, "FPS");
});
