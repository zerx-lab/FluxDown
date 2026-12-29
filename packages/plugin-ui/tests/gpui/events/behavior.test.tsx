// 事件传播、按键与焦点、浮层和无障碍树的回归。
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

/** 无头目标不做命中测试（控件里的透明层收不到触摸），也不把按键送给聚焦视图。Web 目标不支持 `host.handlers`，借此区分。 */
const isHeadless = () =>
  open("./app.tsx", { host: { handlers: { "fluxdown.toast": null } } }).then(
    () => true,
    () => false,
  );

test("presses bubble out of child views and controls like gpui", async () => {
  const headless = await isHeadless();
  const app = await scenario("bubbling");
  const step = async (selector: string, added: string) => {
    const before = log(app);
    await app.press(selector);
    await app.waitFor(`text:${before}${before === "log=" || added === "" ? "" : "|"}${added}`);
  };
  // 子视图里的按下与点击沿整条链到父视图。
  await step("text:child body", "down|child|outer");
  // 禁用元素不调自己的 `on_click`，祖先照常。
  await step("text:disabled div", "down|outer");
  // 控件先调自己的回调，点击继续冒泡。
  await step("text:check", headless ? "down|check:true" : "down|check:true|outer");
  // 标签按下即截断：祖先收不到按下与点击。
  await step("text:tab", headless ? "down|tab" : "tab");
});

test("key bindings try the deepest context first and fall through unhandled actions", async () => {
  if (await isHeadless()) return;
  const app = await scenario("keys");
  await app.press("text:focus area");
  await app.keyboard.press("ctrl+j");
  await app.waitFor("text:log=inner");
  await app.keyboard.press("ctrl+k");
  await app.waitFor("text:log=inner|outer");
});

test("on_size_change reports the first layout and later changes only", async () => {
  const app = await scenario("size");
  await app.waitFor("text:log=size:100");
  await app.press("text:grow");
  await app.waitFor("text:log=size:100|size:200");
});

test("an imperative dialog sizes to its content and closes on escape", async () => {
  const app = await scenario("dialog");
  await app.press("text:open dialog");
  await app.waitFor("text:wide dialog body");
  expect(app.layout("id:wide")?.width).toBe(600);
  await app.keyboard.press("escape");
  await app.waitFor("text:wide dialog body", { state: "gone" });
});

test("an oversized imperative dialog scrolls to its far corner", async () => {
  const app = await scenario("oversized");
  await app.press("text:open dialog");
  await app.waitFor("text:dialog top");
  expect(app.layout("id:corner")?.clipped).toBe(true);
  await app.scroll("id:gpui-dialog", 2000);
  await app.scroll("text:dialog left", 2000);
  expect(app.layout("id:corner")?.clipped).toBe(false);
  await app.press("id:corner");
  await app.waitFor("text:log=corner");
});

test("script key bindings work from focused text fields and leave typing alone", async () => {
  const headless = await isHeadless();
  const app = await scenario("inputs");
  for (const field of ["label:line", "label:area", "label:count"]) {
    // 打空串只让输入框获得焦点。
    await app.type(field, "");
    await app.keyboard.press("ctrl+s");
  }
  await app.waitFor("text:log=save|save|save");
  // `z` 的动作没有处理器：照常打进输入框，祖先的 `on_key_down` 每键收到一次。
  await app.type("label:line", "");
  await app.keyboard.press("q");
  await app.keyboard.press("z");
  await app.waitFor("text:log=save|save|save|q|z");
  expect(app.value("label:line")).toBe("qz");

  // 输入法组字只能在无头目标模拟。
  if (!headless) return;
  await app.compose("label:area", "ni");
  await app.keyboard.press("ctrl+s");
  expect(log(app)).toBe("log=save|save|save|q|z");
  await app.compose("label:area", "");
  await app.keyboard.press("ctrl+s");
  await app.waitFor("text:log=save|save|save|q|z|save");
});

test("on_mouse_down_out fires at press time and only for presses that start outside", async () => {
  const app = await scenario("outside");
  if (await isHeadless()) {
    await app.touch([{ id: 0, actions: [{ type: "down", target: "text:inside" }, { type: "up" }] }]);
    expect(log(app)).toBe("log=");
    await app.touch([{ id: 0, actions: [{ type: "down", target: "text:away" }] }]);
    // 手指还没抬起。
    await app.waitFor("text:log=out");
    await app.touch([{ id: 0, actions: [{ type: "up" }] }]);
  } else {
    await app.drag("text:inside", "text:away");
    expect(log(app)).toBe("log=");
    await app.drag("text:away", "text:inside");
    await app.waitFor("text:log=out");
  }
  expect(log(app)).toBe("log=out");
});

test("popovers open from the right and middle mouse buttons", async () => {
  const app = await scenario("popovers");
  await app.rightClick("text:right trigger");
  await app.waitFor("text:right content");
  await app.keyboard.press("escape");
  await app.waitFor("text:right content", { state: "gone" });
  // 测试工具在 web 目标上发不出中键。
  if (!(await isHeadless())) return;
  await app.press("text:middle trigger", { button: "middle" });
  await app.waitFor("text:middle content");
  await app.waitFor("text:log=right:true|right:false|middle:true");
});

test("an element with a focus handle takes focus and keys even out of the tab order", async () => {
  if (await isHeadless()) return;
  const app = await scenario("focus");
  await app.press("text:focus holder");
  await app.waitFor("text:focused=true");
  await app.keyboard.press("q");
  await app.waitFor("text:log=q");
});

test("switch, toggle and radio report once and then bubble their click once", async () => {
  if (await isHeadless()) return;
  const app = await scenario("controls");
  const seen: string[] = [];
  const expectLog = async (...added: string[]) => {
    seen.push(...added);
    await app.waitFor(`text:log=${seen.join("|")}`);
  };
  // 键盘激活只触发控件自己。第一个停靠点是带 `on_click` 的父级，第二个才是开关。
  await app.keyboard.press("tab");
  await app.keyboard.press("tab");
  await app.keyboard.press("space");
  await expectLog("switch:true");
  await app.press("text:switch");
  await expectLog("switch:false", "outer");
  await app.press("text:toggle");
  await expectLog("toggle:true", "outer");
  await app.press("text:radio");
  await expectLog("radio:true", "outer");
  // 已选中的单选项没有自己的回调，点击照样冒泡。
  await app.press("text:radio");
  await expectLog("outer");
  await app.press("text:second");
  await expectLog("group:1", "outer");
  await app.wait(300);
  expect(log(app)).toBe(`log=${seen.join("|")}`);
});

/** 依次按键；每次都等应用静下来。 */
const keys = async (app: App, ...strokes: string[]) => {
  for (const stroke of strokes) await app.keyboard.press(stroke);
};

test("imperative dialogs trap tab and give focus back layer by layer", async () => {
  if (await isHeadless()) return;
  const app = await scenario("layers");
  // 键盘聚焦“open dialog”（指针按下按钮不移动焦点）。
  await keys(app, "tab", "tab", "enter");
  await app.waitFor("text:dialog inside");
  await keys(app, "tab", "enter");
  await app.waitFor("text:log=dialog");
  // 第二个按钮之后绕回第一个，不落到背后的界面上。
  await keys(app, "tab", "tab", "enter");
  await app.waitFor("text:log=dialog|dialog");
  await keys(app, "shift+tab", "enter");
  await app.waitFor("text:nested inside");
  await keys(app, "tab", "tab", "tab", "enter");
  await app.waitFor("text:log=dialog|dialog|nested");

  // 内层关掉后焦点回到打开它的“dialog more”。
  await keys(app, "escape");
  await app.waitFor("text:nested inside", { state: "gone" });
  await keys(app, "enter");
  await app.waitFor("text:nested inside");
  await keys(app, "escape");
  await app.waitFor("text:nested inside", { state: "gone" });
  // 外层关掉后回到背后的“open dialog”。
  await keys(app, "escape");
  await app.waitFor("text:dialog inside", { state: "gone" });
  await keys(app, "enter");
  await app.waitFor("text:dialog inside");
});

test("sheets trap tab and give focus back to their opener", async () => {
  if (await isHeadless()) return;
  const app = await scenario("layers");
  await keys(app, "tab", "tab", "tab", "enter");
  await app.waitFor("text:sheet inside");
  await keys(app, "tab", "enter");
  await app.waitFor("text:log=sheet");
  await keys(app, "tab", "tab", "enter");
  await app.waitFor("text:log=sheet|sheet");
  await keys(app, "escape");
  await app.waitFor("text:sheet inside", { state: "gone" });
  await keys(app, "enter");
  await app.waitFor("text:sheet inside");
});

test("pressing buttons, checkboxes and radios keeps the text field focused", async () => {
  if (await isHeadless()) return;
  const app = await scenario("keep_focus");
  await app.type("text:field", "a");
  await app.press("id:bold");
  await app.keyboard.press("b");
  await app.press("id:check");
  await app.keyboard.press("c");
  await app.press("id:radio");
  await app.keyboard.press("d");
  await app.waitFor("text:log=bold|check|radio");
  expect(app.value("label:field")).toBe("abcd");
});

test("aria_active_descendant points the list box at the current option", async () => {
  if (await isHeadless()) return;
  const app = await scenario("active_descendant");
  await app.press("text:report");
  await app.waitFor("text:log=active:option 0");
  await app.press("text:row 1");
  await app.press("text:report");
  await app.waitFor("text:log=active:option 0|active:option 1");
  await app.press("text:row 0");
  await app.press("text:report");
  await app.waitFor("text:log=active:option 0|active:option 1|active:option 0");
});

test("accordion triggers bubble; disabled and loading buttons swallow the press", async () => {
  if (await isHeadless()) return;
  const app = await scenario("triggers");
  await app.press("text:section");
  await app.waitFor("text:log=down|toggle:0|outer");
  // 按不下禁用按钮本身：按在父级上、落点在按钮里。
  const outer = app.layout("id:outer")!;
  for (const id of ["disabled", "loading", "bare"]) {
    const button = app.layout(`id:${id}`)!;
    await app.press("id:outer", { position: { x: button.x - outer.x + button.width / 2, y: button.y - outer.y + button.height / 2 } });
  }
  await app.press("text:plain");
  await app.waitFor("text:log=down|toggle:0|outer|down|outer");
});
