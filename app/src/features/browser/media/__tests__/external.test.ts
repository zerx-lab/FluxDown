// 网页要打开其他应用：写明应用与网站，拒绝后短时间内不再弹。
import type { App } from "nsh/test";
import { expect, test } from "nsh/test";
import { createFakeHost } from "../../../../bridge/fake/host";
import { openFixture } from "../../../../shell/__tests__/harness";
import { navigate, WEB } from "../../__tests__/harness";
import type { ExternalRequest } from "../../component";
import { openWeb } from "./harness";

const ask = (app: App, id: string, patch: Partial<ExternalRequest> = {}): Promise<void> =>
  app.nativeEvent(WEB, "external", { id, url: "weixin://dl/business/?ticket=abc", appLabel: "微信", mainFrame: true, byUser: false, ...patch });

/** 外壳收到的答复。 */
const answers = (app: App): unknown[] =>
  (app.nativeCommands(WEB) ?? []).filter(({ name }) => name === "openExternal").map(({ args }) => args);

const answered = (app: App, count: number): Promise<void> => app.waitUntil(() => answers(app).length === count);

test("写明应用名与发起的网站，同意后打开", async () => {
  const { app } = await openWeb();
  app.onDialog(() => "打开");
  await ask(app, "x1");
  await answered(app, 1);
  expect(app.dialogs()[0]).toMatchObject({ title: "打开「微信」？" });
  expect(app.dialogs()[0]?.message).toContain("video.example.com");
  expect(answers(app)).toEqual([{ id: "x1", allow: true }]);
});

test("说不出应用名时写出地址，不带参数", async () => {
  const { app } = await openWeb();
  await ask(app, "x1", { appLabel: null });
  await answered(app, 1);
  expect(app.dialogs()[0]).toMatchObject({ title: "打开其他应用？" });
  expect(app.dialogs()[0]?.message).toContain("weixin://dl/business/");
  expect(app.dialogs()[0]?.message).not.toContain("ticket");
});

test("拒绝后同一网站短时间内不经点按再要求：直接拒绝；用户点的、过后或换了网站的会再问", async () => {
  const { app } = await openWeb();
  await ask(app, "x1");
  await answered(app, 1);
  await ask(app, "x2");
  await ask(app, "x3", { appLabel: "应用商店" });
  await answered(app, 3);
  expect(app.dialogs()).toHaveLength(1);
  expect(answers(app).slice(1)).toEqual([
    { id: "x2", allow: false },
    { id: "x3", allow: false },
  ]);
  await ask(app, "x4", { byUser: true });
  await answered(app, 4);
  expect(app.dialogs()).toHaveLength(2);
  await navigate(app, { url: "https://shop.example.net/item/1" });
  await ask(app, "x5");
  await answered(app, 5);
  expect(app.dialogs()).toHaveLength(3);
  await app.clock?.runFor(31_000);
  await ask(app, "x6");
  await answered(app, 6);
  expect(app.dialogs()).toHaveLength(4);
});

test("嵌入的内容要求的：不写成是这个网站；拒绝它之后，网站自己的链接照样会问", async () => {
  const { app } = await openWeb();
  await ask(app, "x1", { mainFrame: false });
  await answered(app, 1);
  expect(app.dialogs()[0]?.message).toContain("网页中嵌入的内容");
  expect(app.dialogs()[0]?.message).not.toContain("video.example.com");
  await ask(app, "x2", { mainFrame: false });
  await answered(app, 2);
  expect(app.dialogs()).toHaveLength(1);
  await ask(app, "x3");
  await answered(app, 3);
  expect(app.dialogs()).toHaveLength(2);
});

test("正在问时又来几次：只问一次，答应的是最后一次同样的；另一个应用没有问过，不打开", async () => {
  const { app } = await openFixture(createFakeHost(), "./fixtures/media.tsx");
  app.onDialog(() => "打开");
  await app.press("role:button[连着要求三次]");
  await app.waitUntil(() => app.texts("id:answers")[0] === "x1 不打开，x3 不打开，x2 打开");
  expect(app.dialogs()).toHaveLength(1);
  expect(app.dialogs()[0]?.message).toContain("这个网页");
});
