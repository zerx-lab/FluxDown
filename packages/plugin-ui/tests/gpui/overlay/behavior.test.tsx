// 经脚本接口操作本组组件，断言脚本收到的事件与参数。
import { type App, expect, open, test } from "nsh/test";

const scenario = (view: string) =>
  open("./app.tsx", {
    width: 720,
    height: 800,
    platform: "macos",
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
    },
  });

const log = (app: App) => app.texts().find((text) => text.startsWith("log=")) ?? "";

test("accordion reports the open indices and collapsible hides content", async () => {
  const app = await scenario("disclosure");
  await app.waitFor("text:body one");
  expect(app.texts()).toContain("revealed");
  expect(app.texts()).not.toContain("hidden part");
  await app.press("text:Second");
  await app.waitFor("text:body two");
  expect(log(app)).toBe("log=toggle:0,1");
});

test("tabs, stepper and pagination report the chosen index", async () => {
  const app = await scenario("navigation");
  await app.press("text:Files");
  await app.press("text:Profile");
  await app.press("text:Next");
  await app.waitFor("text:log=tab:1|step:1|page:2");
  await expect(app.press("text:Locked")).rejects.toThrow("disabled");
  expect(log(app)).toBe("log=tab:1|step:1|page:2");
});

test("menu items dispatch actions and callbacks", async () => {
  const app = await scenario("menus");
  await app.press("text:File");
  await app.press("text:Save");
  await app.waitFor("text:log=action:doc.save");
  await app.press("text:Native");
  await app.press("text:Save native");
  await app.press("text:Actions");
  await app.press("text:Rename");
  await app.press("text:Run");
  await app.press("id:dropdown-menu:split");
  await app.press("text:Run all");
  await app.waitFor("text:log=action:doc.save|action:doc.save|rename|run|all");
});

test("escape closes a menu and returns focus to its trigger", async () => {
  const app = await scenario("menus");
  // 第一个停靠点是声明了 `on_action` 的根元素，第二个才是菜单栏标题。
  await app.keyboard.press("tab");
  await app.keyboard.press("tab");
  await app.keyboard.press("enter");
  await app.waitFor("text:Save");
  await app.keyboard.press("escape");
  await app.waitFor("text:Save", { state: "gone" });
  await app.keyboard.press("enter");
  await app.waitFor("text:Save");
});

test("command filters, confirms by keyboard with the index path and cancels", async () => {
  const app = await scenario("command");
  await app.waitFor("text:Close window");
  await app.type("label:Commands", "close");
  await app.waitFor("text:Open file", { state: "gone" });
  await app.keyboard.press("enter");
  const typed = "log=query:c|query:cl|query:clo|query:clos|query:close";
  await app.waitFor(`text:${typed}|confirm:1:0`);
  await app.keyboard.press("escape");
  await app.keyboard.press("escape");
  await app.waitFor(`text:${typed}|confirm:1:0|query:|cancel`);
});

test("dialog confirms, cancels with escape and returns focus", async () => {
  const app = await scenario("dialogs");
  await app.press("text:Edit");
  await app.waitFor("text:dialog body");
  await app.keyboard.press("escape");
  await app.waitFor("text:dialog body", { state: "gone" });
  expect(log(app)).toBe("log=cancel|close");

  await app.press("text:Delete");
  await app.waitFor("text:This cannot be undone.");
  await app.press("text:OK");
  await app.waitFor("text:This cannot be undone.", { state: "gone" });
  expect(log(app)).toBe("log=cancel|close|deleted|alert-closed");

  await app.press("text:Panel");
  await app.waitFor("text:sheet body");
  await app.press("id:sheet:close");
  await app.waitFor("text:sheet body", { state: "gone" });
  expect(log(app)).toContain("sheet-closed");
});

test("enter confirms an open dialog and the keyboard reopens it", async () => {
  const app = await scenario("dialogs");
  await app.keyboard.press("tab");
  await app.keyboard.press("enter");
  await app.waitFor("text:dialog body");
  await app.keyboard.press("enter");
  await app.waitFor("text:dialog body", { state: "gone" });
  expect(log(app)).toBe("log=ok|close");
  await app.keyboard.press("enter");
  await app.waitFor("text:dialog body");
});

test("popovers report open changes; hover card and popup show content", async () => {
  const app = await scenario("popovers");
  await app.waitFor("text:popup body");
  await app.press("text:Details");
  await app.waitFor("text:popover body");
  await app.keyboard.press("escape");
  await app.waitFor("text:popover body", { state: "gone" });
  expect(log(app)).toBe("log=popover:true|popover:false");
  await app.press("text:Toggle base");
  await app.waitFor("text:base body");
  expect(log(app)).toContain("base:true");
  await app.keyboard.press("escape");
  await app.waitFor("text:base body", { state: "gone" });
  await app.hover("text:hover me");
  await app.waitFor("text:card body");
});

test("select and combobox report the chosen row id", async () => {
  const app = await scenario("select");
  await app.press("text:Pick one");
  await app.press("text:Beta");
  await app.waitFor("text:log=selected:b");
  await app.press("text:Search one");
  await app.press("text:Alpha");
  await app.waitFor("text:log=selected:b|changed:a|confirmed:a");
});

// 无头运行只把硬件按键交给快捷键与输入框，普通视图的 `onKeyDown` 收不到；本条只在 `--target web` 下有意义。
test("base select asks to open from the keyboard (web)", async () => {
  // Web 目标不支持 `host.handlers`，借此区分运行目标。
  const headless = await open("./app.tsx", { host: { handlers: { "fluxdown.toast": null } } }).then(
    () => true,
    () => false,
  );
  if (headless) return;
  const app = await scenario("select");
  for (let stop = 0; stop < 3; stop++) await app.keyboard.press("tab");
  await app.keyboard.press("down");
  await app.waitFor("text:log=open:true");
});

test("sidebar items click, submenu shows, toggle collapses, list rows render", async () => {
  const app = await scenario("sidebar");
  await app.waitFor("text:Row two");
  await app.press("text:Archive");
  await app.press("text:Projects");
  await app.waitFor("text:log=archive|projects:1");
  await app.press("label:Toggle sidebar");
  await app.waitFor("text:Archive", { state: "gone" });
});
