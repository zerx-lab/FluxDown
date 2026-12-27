// iOS 宽窗口：列表与详情各是一个系统导航栈，读写同一份标签栈。
import { expect, test } from "nsh/test";
import { openShell } from "./harness";

const title = (text: string) => `role:header[${text}]`;
const openWide = () => openShell({ params: { platform: "ios" }, open: { platform: "ios", width: 1024, height: 768 } });

test("右栏里再进一层，系统返回只退这一层，下面那页没有重来", async () => {
  const { app } = await openWide();
  await app.press("打开任务");
  await app.type("label:草稿", "写了一半");
  await app.press("再进一层");
  await app.waitUntil(() => app.shows(title("任务组 g1")));
  await app.back();
  await app.waitUntil(() => app.shows(title("任务 t1")));
  expect(app.value("label:草稿")).toBe("写了一半");
  expect(app.shows("打开任务")).toBe(true);
});

test("换掉垫在下面的页：上面那页不动，返回后是换上来的页", async () => {
  const { app } = await openWide();
  await app.press("打开任务");
  await app.press("再进一层");
  await app.waitUntil(() => app.shows(title("任务组 g1")));
  await app.type("label:草稿", "写了一半");
  await app.press("换成新编号");
  expect(app.shows(title("任务组 g1"))).toBe(true);
  expect(app.value("label:草稿")).toBe("写了一半");
  await app.back();
  await app.waitUntil(() => app.shows(title("任务 t1+")));
});

test("窗口变窄后再返回，列表里的输入还在", async () => {
  const { app } = await openWide();
  await app.type("label:备注", "晚上再下");
  await app.press("打开任务");
  await app.setViewport(390, 844);
  await app.waitUntil(() => app.shows("再进一层"));
  await app.back();
  await app.waitUntil(() => app.shows("打开任务"));
  expect(app.value("label:备注")).toBe("晚上再下");
});
