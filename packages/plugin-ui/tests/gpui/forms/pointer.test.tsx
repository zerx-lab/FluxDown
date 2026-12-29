// 指针冒泡与截断、聚焦控件的按键：只在 web 目标有断言。
import { type App, expect, open, test } from "nsh/test";

const scenario = () =>
  open("./app.tsx", {
    width: 560,
    height: 1100,
    platform: "macos",
    host: {
      params: { mode: "gpui", identity: "t@t", view: "pointer", taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
    },
  });

/** 无头目标不做命中测试，也不把按键送给聚焦视图。Web 目标不支持 `host.handlers`，借此区分。 */
const isHeadless = () =>
  open("./app.tsx", { host: { handlers: { "fluxdown.toast": null } } }).then(
    () => true,
    () => false,
  );

const log = (app: App) => app.texts().find((text) => text.startsWith("log=")) ?? "";

/** 做一步，断言日志新增了什么（`""` 为没有新增）。 */
async function step(app: App, run: () => Promise<unknown>, added: string) {
  const before = log(app);
  await run();
  if (added) await app.waitFor(`text:${before}${before === "log=" ? "" : "|"}${added}`);
  else {
    await app.wait(100);
    expect(log(app)).toBe(before);
  }
}

/** `selector` 在外层容器里的中心点：驱动器拒绝点禁用控件，只能按外层里的这个位置。 */
function within(app: App, selector: string) {
  const outer = app.layout("id:outer")!;
  const at = app.layout(selector)!;
  return { x: at.x - outer.x + at.width / 2, y: at.y - outer.y + at.height / 2 };
}

test("control clicks bubble, and controls that stop propagation do", async () => {
  if (await isHeadless()) return;
  const app = await scenario();
  await step(app, () => app.press("text:10"), "down|day:2026-03-10|click");
  await step(app, () => app.press("label:Star 4 of 5"), "down|stars:4|click");
  await step(app, () => app.press("text:Account"), "down|step:0|click");
  await step(app, () => app.press("label:Page 2"), "down|page:2|click");
  // 当前页没有处理器，点击照常冒泡。
  await step(app, () => app.press("label:Page 1"), "down|click");
  // 禁用的翻页按钮吞掉按下；省略号是浮层触发器，同样截断。
  await step(app, () => app.press("id:outer", { position: within(app, "label:Previous") }), "");
  await step(app, () => app.press("label:More pages"), "");
  // 菜单项排在日历的同名日期之后。
  await step(app, () => app.press("text:6 >> nth=1"), "page:6");
  await step(app, () => app.press("label:OTP"), "down|click");
  // 时间段截断，段外照常。
  await step(app, () => app.press("text:00 >> nth=0"), "");
  await step(app, () => app.press("label:Time", { position: { x: 2, y: 16 } }), "down|click");
  // 取色器是浮层触发器，按下与点击都不到祖先。
  await step(app, () => app.press("text:Accent"), "");
  await app.keyboard.press("escape");
  await step(app, () => app.press("label:Select a date"), "down|click");
});

test("a focused code field hands the script every key it does not take", async () => {
  if (await isHeadless()) return;
  const app = await scenario();
  await app.press("label:OTP");
  await app.waitFor("text:log=down|click");
  const press = (key: string, added: string) => step(app, () => app.keyboard.press(key), added);
  await press("a", "key:a");
  await press("1", "code:1");
  await press("backspace", "code:");
  await press("left", "key:left");
  for (const [key, code] of [["1", "1"], ["2", "12"], ["3", "123"], ["4", "1234"]]) await press(key!, `code:${code}`);
  // 填满后数字放行。
  await press("5", "key:5");
});

test("the headless date picker has no keys of its own", async () => {
  if (await isHeadless()) return;
  const app = await scenario();
  await app.press("text:focus picker");
  await app.waitFor("text:log=down|click");
  await step(app, () => app.keyboard.press("escape"), "key:escape");
});

test("the date picker clears on delete and reopens on the month it was left at", async () => {
  if (await isHeadless()) return;
  const app = await scenario();
  const months = () => app.texts().filter((line) => /^(January|February|March|April|May|June|July|August|September|October|November|December)$/.test(line));
  const field = "label:Select a date";
  await app.press(field);
  const opened = months().length;
  await app.press("label:Next month >> nth=1");
  const left = months().at(-1);
  await app.keyboard.press("escape");
  await app.press(field);
  expect(months()).toHaveLength(opened);
  expect(months().at(-1)).toBe(left);
  await app.press("text:10 >> nth=1");
  const picked = () => app.texts().some((line) => /^\d\d\/10\/\d{4}$/.test(line));
  expect(picked()).toBe(true);
  await app.keyboard.press("delete");
  await app.waitFor("text:Select a date");
  expect(picked()).toBe(false);
});
