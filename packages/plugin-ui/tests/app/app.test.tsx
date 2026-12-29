// SDK 应用接口（`src/app`）与宿主契约的对应关系。
import { expect, open, test } from "nsh/test";

const start = (closable: boolean) =>
  open("./app.tsx", {
    host: {
      params: {
        mode: "app", identity: "a@b", view: "home", taskId: "t1", locale: "zh", theme: { revision: 1, dark: false, tokens: {} },
        closable, routes: ["downloads", "view:home"], privileged: true,
      },
      handlers: {
        "fluxdown.invoke": 3, "fluxdown.call": ["task"], "fluxdown.toast": null, "fluxdown.close": null,
        "fluxdown.navigate": null, "fluxdown.copy": null, "fluxdown.openUrl": null,
      },
    },
  });

test("参数可同步读取，语言与主题随宿主变化", async () => {
  const app = await start(false);
  await app.waitFor("a@b home t1 zh 1");
  await app.host!.send("fluxdown.locale", "en");
  await app.host!.send("fluxdown.theme", { revision: 2, dark: true, tokens: {} });
  await app.waitFor("a@b home t1 en 2");
});

test("invoke 与 call 传递参数并返回结果", async () => {
  const app = await start(false);
  await app.press("invoke");
  await app.waitFor("3");
  await app.press("call");
  await app.waitFor('["task"]');
  expect(app.host!.calls().map(({ name, data }) => ({ name, data }))).toEqual([
    { name: "fluxdown.invoke", data: { name: "sum", args: { a: 1 } } },
    { name: "fluxdown.call", data: { method: "daemon.task.list", params: null } },
  ]);
});

test("invoke 失败时给出脚本抛出的原文；没有原文时原样抛出", async () => {
  const reasons = [
    JSON.stringify({ code: "invalidArgument", retryable: false, pluginDetail: { kind: "scriptError", message: "链接已过期" } }),
    JSON.stringify({ code: "unavailable", retryable: true }),
    // 超时等被主机中止的，不冒充插件自己抛的错。
    JSON.stringify({ code: "internal", retryable: false, pluginDetail: { kind: "scriptError", message: "脚本执行超时" } }),
    "fluxdown.invoke: offline",
  ];
  const app = await open("./app.tsx", {
    host: {
      params: {
        mode: "app", identity: "a@b", view: "home", taskId: null, locale: "zh", theme: { revision: 1, dark: false, tokens: {} },
        closable: false, routes: [], privileged: false,
      },
      handlers: { "fluxdown.invoke": () => { throw new Error(reasons.shift()); } },
    },
  });
  for (const shown of ["链接已过期", reasons[1]!, reasons[2]!, reasons[3]!]) {
    await app.press("invoke-failing");
    await app.waitFor(JSON.stringify(shown));
  }
});

test("内嵌页不能关闭，窗口可以", async () => {
  const embedded = await start(false);
  await embedded.press("close");
  await embedded.waitFor("false");
  expect(embedded.host!.posts()).toHaveLength(0);
  const windowed = await start(true);
  await windowed.press("close");
  await windowed.waitFor("true");
  expect(windowed.host!.posts().map((post) => post.name)).toEqual(["fluxdown.close"]);
});

test("跳转只接受存在的页面，其余消息原样发出", async () => {
  const app = await start(false);
  await app.press("navigate-unknown");
  await app.waitFor('"Error: fluxdown.navigate: unknown target {\\"view\\":\\"nope\\"}"');
  await app.press("navigate");
  await app.press("posts");
  expect(app.host!.posts().map(({ name, data }) => ({ name, data }))).toEqual([
    { name: "fluxdown.navigate", data: { target: "view:home" } },
    { name: "fluxdown.toast", data: { level: "success", text: "ok" } },
    { name: "fluxdown.copy", data: { text: "text" } },
    { name: "fluxdown.openUrl", data: { url: "https://example.com" } },
  ]);
});
