import { type App, expect, open, test } from "nsh/test";

/** `waitFor` 按整段文本匹配；这里按片段等。 */
const see = (app: App, fragment: string) => app.waitUntil(() => app.texts().join("\n").includes(fragment));

const scenario = (view: string, height = 900) =>
  open("./app.tsx", {
    width: 720,
    height,
    platform: "macos",
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
      handlers: { "fluxdown.toast": null },
    },
  });

test("invalid arguments throw like gpui-shell", async () => {
  const app = await scenario("errors", 1100);
  const texts = app.texts().join("\n");
  for (const line of [
    "chart-child:charts do not accept children",
    "chart-callback:chart expects a row snapshot callback",
    "chart-margin:tick_margin expects a positive integer",
    "carousel-index:CarouselState selected_index must be within item_count",
    "carousel-axis:CarouselState axis expects horizontal or vertical",
    "carousel-child:Carousel accepts only registered CarouselContent or CarouselPrevious",
    "carousel-selected:Carousel does not declare `selected`",
    "diff-patch:patch line 1: expected a unified or Git diff",
    "diff-hunk:patch line 6: hunk ended before its declared line counts",
    "editor-language:EditorState language expects rust or json",
    "editor-tab:set_tab_size tab_size must be a whole number from 1 to 16, got 0",
    "editor-range:token range splits a Unicode grapheme",
    "settings-child:Settings accepts only registered SettingPage children; received SettingGroup",
    "settings-page-style:SettingPage carries data rather than a box, so it does not implement Styled",
    "settings-width:sidebar_width must be a positive finite number",
    "question-shortcuts:Questionnaire.shortcuts expects letters or numbers",
    "question-choice:QuestionnaireChoice expects a non-empty value and label",
    "released:this EditorState has been released",
  ])
    expect(texts).toContain(line);
});

test("charts draw their rows and report bad data", async () => {
  const app = await scenario("charts");
  await see(app, "Failed to build BarChart data: chart row 0 must have finite number field `value`");
  await see(app, "Mon");
  expect(app.count("label:Mon: 42, Tue: 58, Wed: 36, Thu: 71, Fri: 64")).toBeGreaterThan(0);
});

test("carousel controls, pagination and keys report on_change", async () => {
  const app = await scenario("carousel");
  await see(app, "changes=");
  await expect(app.press("label:Previous slide")).rejects.toThrow("disabled");
  await app.press("label:Next slide");
  await see(app, "changes=1");
  await app.press("label:Go to slide 3");
  await see(app, "changes=1,2");
  await expect(app.press("label:Next slide")).rejects.toThrow("disabled");
  await app.press("label:Previous slide");
  await see(app, "changes=1,2,1");
  // 指针点击不移动焦点；Tab 进入轮播后方向键翻页。
  await app.keyboard.press("Tab");
  await app.keyboard.press("ArrowLeft");
  await see(app, "changes=1,2,1,0");
});

test("editor state reads back selection and edits", async () => {
  const app = await scenario("code", 1100);
  await app.press("text:Select");
  await see(app, "state=3-7|fn main() {");
  await app.press("text:Replace");
  await see(app, "state=8-8|fn start() {");
  await app.press("text:No wrap");
  await app.press("text:Tab 8");
  await app.press("text:Read");
  await see(app, "state=8-8|fn start() {");
});

test("diff shows file header and hunk separators", async () => {
  const app = await scenario("code", 1100);
  await see(app, "src/queue.rs");
  await see(app, "@@ -12,4 +12,5 @@ impl Queue {");
  await see(app, "11 lines not in patch");
  // 按文件头折叠第一个 diff(只有它显示 `@@` 行),再展开。
  await app.press("label:Collapse src/queue.rs >> nth=0");
  await app.waitUntil(() => !app.texts().join("\n").includes("@@ -12,4"));
  await app.press("label:Expand src/queue.rs >> nth=0");
  await see(app, "@@ -12,4 +12,5 @@ impl Queue {");
});

test("settings switch pages, search and keep field callbacks", async () => {
  const app = await scenario("settings");
  await see(app, "Automatic updates");
  await app.press("id:compact");
  await see(app, "compact=true");
  await app.type("id:settings:search", "release");
  await app.waitUntil(() => !app.texts().join("\n").includes("Theme"));
  await see(app, "Automatic updates");
  await app.clear("id:settings:search");
  await app.type("id:settings:search", "zzz");
  await see(app, "No matching settings");
  await app.clear("id:settings:search");
  await app.press("id:settings:page:网络与代理 🌐 with a very long page name that must truncate");
  await see(app, "proxy-field");
});

test("questionnaire validates, shortcuts advance and the freeform input reaches the script", async () => {
  const app = await scenario("questionnaire");
  await see(app, "Question 1 of 2");
  await app.press("id:action:Next");
  await see(app, "Choose an answer to continue.");
  await app.press("id:choice:delegation");
  await see(app, "Question 2 of 2");
  await app.press("id:action:Previous");
  await see(app, "Question 1 of 2");
  await app.type("label:Another direction", "Offline");
  await see(app, "typed=Offline");
  await app.press("id:action:Next");
  await see(app, "Question 2 of 2");
  await app.keyboard.press("a");
  await app.press("id:choice:warm");
  await app.press("id:action:Submit");
  await see(app, "Question 2 of 2");
  expect(app.texts().join("\n")).not.toContain("Choose an answer");
});

test("enter confirms a filled answer from the input and from a selected choice", async () => {
  const app = await scenario("questionnaire");
  await app.type("label:Another direction", "Offline");
  await app.keyboard.press("Enter");
  await see(app, "Question 2 of 2");
  // Tab 从题目进到第一个答案,空格选中;回车确认后它仍是选中的。
  await app.keyboard.press("Tab");
  await app.keyboard.press("Space");
  await app.keyboard.press("Enter");
  expect(app.accessibility("id:choice:direct")?.checked).toBe("true");
});
