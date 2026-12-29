import { expect, open, test } from "nsh/test";
import { applyNullary, applyParam, NULLARY_STYLES, type Style, unknownMessage } from "../../src/gpui/style";

const scenario = (view: string, closable = false) =>
  open("./app.tsx", {
    width: 720,
    height: 900,
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable, routes: ["downloads"], privileged: false },
      handlers: { "fluxdown.toast": null, "fluxdown.close": null, "fluxdown.navigate": null, "fluxdown.copy": null, "fluxdown.openUrl": null },
    },
  });

function styled(...calls: (string | [string, unknown])[]): Style {
  const style: Style = {};
  for (const call of calls) {
    if (typeof call === "string") applyNullary(NULLARY_STYLES[call]!, style);
    else applyParam(call[0] as Parameters<typeof applyParam>[0], call[1], style);
  }
  return style;
}

test("generated and parametric styles match gpui semantics", () => {
  expect(styled("p_4")).toEqual({ paddingTop: 16, paddingRight: 16, paddingBottom: 16, paddingLeft: 16 });
  expect(styled("flex_1")).toEqual({ flexGrow: 1, flexShrink: 1, flexBasis: "0%" });
  expect(styled("truncate")).toEqual({ overflowX: "hidden", overflowY: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" });
  expect(styled(["p", 3], ["w", "50%"], ["line_height", 1.5])).toEqual({
    paddingTop: 3, paddingRight: 3, paddingBottom: 3, paddingLeft: 3, width: "50%", lineHeightRatio: 1.5,
  });
  expect(styled(["bg", "#abc"])).toEqual({ backgroundColor: "#aabbccff" });
  expect(() => styled(["bg", "red"])).toThrow("color");
  expect(unknownMessage("items_centre")).toContain("items_center");
});

test("lifecycle, single-use elements, propagation and expired contexts", async () => {
  const app = await scenario("lifecycle");
  await app.waitFor("text:init:event");
  const texts = app.texts().join("\n");
  expect(texts).toContain("reuse:element `div` was already added to a parent; elements are single-use values");
  expect(texts).toContain("notify:cx.notify() is not allowed during the `render` phase");
  expect(texts).toContain("typo:");
  expect(texts).toContain("items_center");
  expect(texts).toContain("deep:this element would nest the description more than 64 levels deep");
  await app.press("text:add");
  await app.waitFor("count=1");
  expect(app.texts()).not.toContain("outer");
  await app.press("text:bubble");
  await app.waitFor("text:outer");
  expect(app.texts().filter((line) => line === "outer").length).toBe(1);
  await app.press("text:expired");
  await app.waitFor("text:slept");
  expect(app.texts().join("\n")).toContain("stale:cx is no longer valid");
});

test("virtual lists only materialize visible rows", async () => {
  const app = await scenario("lists");
  await app.waitFor("row 0");
  await app.waitFor("fixed 0");
  await app.press("id:report");
  const rendered = Number(app.texts().find((line) => line.startsWith("rendered="))!.slice(9));
  expect(rendered).toBeGreaterThan(0);
  expect(rendered).toBeLessThan(100);
  expect(app.texts()).not.toContain("row 4999");
  await app.press("text:fixed 1");
  await app.waitFor("clicked=v1");
});

test("dialogs, sheets and toasts follow the window API", async () => {
  const app = await scenario("overlays");
  await app.waitFor("window.push_toast(options) is not allowed during the `render` phase; overlays may only be opened or closed while handling an event or a task");
  await app.press("text:bad-toast");
  await app.waitFor("unknown option `colour` for window.push_toast(options); expected title, description, level, timeout or id");
  await app.press("text:dialog");
  await app.waitFor("dialog count 0");
  await app.press("text:bump");
  await app.waitFor("dialog count 1");
  await app.press("text:close");
  await app.waitFor("dialog count 1", { state: "gone" });
  await app.press("text:toast");
  await app.waitFor("all good");
  await app.press("id:gpui-toast");
  await app.waitFor("all good", { state: "gone" });
  await app.press("text:sheet");
  await app.waitFor("sheet body");
});

test("input state, disabled buttons and fluxdown host calls", async () => {
  const app = await scenario("inputs", true);
  await app.waitFor("value=");
  await app.type("label:query", "abc");
  await app.waitFor("value=abc");
  await expect(app.press("text:off")).rejects.toThrow("disabled");
  await app.press("text:nav");
  await app.waitFor('fluxdown.navigate: unknown target "nowhere"');
  await app.waitFor("closed=true");
  expect(app.texts()).not.toContain("off-clicked");
  expect(app.host!.posts().map((post) => post.name)).toContain("fluxdown.close");
});
