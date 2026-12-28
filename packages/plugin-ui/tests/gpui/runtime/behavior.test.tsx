// 运行时语义：脚本可观察到的调用顺序与回调范围，对照 gpui-shell。
import { type App, expect, open, test } from "nsh/test";

const scenario = (view: string) =>
  open("./app.tsx", {
    width: 720,
    height: 900,
    platform: "macos",
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
    },
  });

const line = (app: App, prefix: string) => app.texts().find((text) => text.startsWith(prefix)) ?? "";

const framed = (view: string, platform: "android" | "macos", width = 720) =>
  open("./app.tsx", {
    width,
    height: 900,
    platform,
    host: {
      params: { mode: "gpui", identity: "t@t", view, taskId: null, locale: "en", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
      handlers: { "fluxdown.contentWidth": null },
    },
  });

test("on a phone, content wider than the frame reports the width that fits it", async () => {
  const app = await framed("wide", "android");
  await app.waitFor("text:Button number 0");
  expect(app.shows("text:Button number 7")).toBe(false);
  await app.waitUntil(() => app.host!.posts().length > 0);
  const posts = app.host!.posts();
  expect(posts.length).toBe(1);
  expect(posts[0]!.name).toBe("fluxdown.contentWidth");
  const { width } = posts[0]!.data as { width: number };
  // 整段文字不折行时远超这个宽度。
  expect(width).toBeLessThan(2000);
  const widened = await framed("wide", "android", width);
  await widened.waitFor("text:Button number 7");
  expect(widened.host!.posts()).toEqual([]);
});

test("a narrower frame after a rotation does not report the old width", async () => {
  const app = await framed("narrow", "android", 1148);
  await app.waitUntil(() => app.texts().some((text) => text.startsWith("words")));
  await app.setViewport(788, 900);
  expect(app.host!.posts()).toEqual([]);
});

test("wrapping text and other hosts report no width", async () => {
  const narrow = await framed("narrow", "android");
  await narrow.waitUntil(() => narrow.texts().some((text) => text.startsWith("words")));
  expect(narrow.host!.posts()).toEqual([]);
  const desktop = await framed("wide", "macos");
  await desktop.waitFor("text:Button number 0");
  expect(desktop.host!.posts()).toEqual([]);
});

test("cx.spawn runs its body before returning, also around a closing dialog", async () => {
  const app = await scenario("spawn");
  await app.waitFor("text:items=1");
  await app.press("text:go");
  await app.waitFor("text:busy=true");
  expect(line(app, "log=")).toBe("log=body,after:false:true");
  const logged = ["body", "after:false:true"];
  for (const tag of ["close-first", "spawn-first"]) {
    await app.press(`id:${tag}`);
    await app.press(`id:ok-${tag}`);
    await app.press("id:show");
    logged.push(`invoke:${tag}`);
    await app.waitFor(`text:log=${logged.join(",")}`);
  }
});

test("cx.new builds views after the host call, in creation order", async () => {
  const app = await scenario("order");
  await app.waitFor("text:order=root,child1:2,child2:2,leaf:child1,leaf:child2");
});

test("queued creation, updates and releases keep native ordering and failures", async () => {
  const app = await scenario("entities");
  await app.waitFor("text:v=1:false");
  await app.press("id:show");
  expect(line(app, "log=")).toContain("cx.new(Class, props) cannot run during render; create retained views from init(), an event handler or a task");

  await app.press("id:make");
  await app.waitFor("text:v=6:false");
  expect(line(app, "log=")).toContain("after-new|init:5|update:6");

  // update 抛错：父级处理器照常走完，子视图自身属性回滚。
  await app.press("id:bad");
  await app.wait(20);
  expect(line(app, "log=")).toMatch(/\|after-bad$/);
  expect(app.texts()).toContain("v=1:false");

  await app.press("id:async");
  await app.waitFor("text:seen=ready");

  // 构造失败只上报；同批靠后的创建一并丢弃。
  await app.press("id:fail");
  await app.press("id:probe");
  await app.wait(20);
  const refused = "this Entity has been released and can no longer be updated";
  expect(line(app, "log=")).toContain(`after-fail|${refused}|${refused}`);
  expect(line(app, "log=")).not.toContain("init:7");

  // 先排队的更新仍在释放前执行。
  await app.press("id:release");
  await app.wait(20);
  await app.press("id:show");
  await app.wait(20);
  expect(line(app, "log=")).toContain(`release:true:false|${refused}|cx.notify(entity) expects a live Entity from the current application|update:9`);
  await app.press("id:remount");
  await app.waitFor("text:this Entity has been released and can no longer be mounted");
});

test("element callbacks can use the cx of the render that declared them", async () => {
  const app = await scenario("callbacks");
  await app.waitFor("text:uniform 0");
  await app.waitFor("text:list 0");
  await app.waitFor("text:virtual 0");
  await app.press("id:select");
  await app.waitFor("text:row Alpha light light light");
});

test("row handlers sit between the row content and the list's ancestors", async () => {
  const app = await scenario("clicks");
  const after = async (step: () => Promise<void>, expected: string) => {
    await app.press("id:clear");
    await step();
    await app.waitFor(`text:log=${expected}`);
  };
  await after(() => app.press("id:fav"), "fav,item:k0,outer");
  await after(() => app.press("id:plain"), "item:k0,outer");
  await after(() => app.press("id:stop"), "stop");
  // 右击坐标相对行盒（行高 80），无论行内谁接住了按下。
  await after(() => app.rightClick("id:menu"), "inner,secondary:k0:2:80");
  await after(() => app.rightClick("id:plain"), "secondary:k0:3:80");
});

test("open_dialog returns the dialog stack depth", async () => {
  const app = await scenario("depth");
  await app.press("id:go");
  await app.waitFor("text:depths=1,2,2,1");
});

test("Combobox shows a search box unless searchable(false)", async () => {
  const app = await scenario("combobox");
  await app.press("id:searching");
  await app.waitFor("label:Search");
  await app.type("label:Search", "Bet");
  await app.waitFor("text:Alpha", { state: "gone" });
  await app.keyboard.press("escape");
  await app.waitFor("label:Search", { state: "gone" });
  await app.press("id:fixed");
  await app.waitFor("text:Beta");
  await expect(app.waitFor("label:Search", { timeout: 200 })).rejects.toThrow();
});

test("scripted selections move the real caret", async () => {
  const app = await scenario("caret");
  // 挂载时接上已存的选区不得抢焦点。
  await app.wait(50);
  expect(app.texts()).toContain("focused=0");
  await app.type("label:first", "!");
  await app.waitFor("text:value=hello!");
  await app.keyboard.press("x");
  await app.waitFor("text:value=AB!");
  await app.keyboard.press("y");
  await app.waitFor("text:value=ABy!");
  // 挂载前设下的选区随状态保留。
  await app.keyboard.press("z");
  await app.waitFor("text:other=zworld");
});

test("scroll handles keep their position across remounts", async () => {
  const app = await scenario("scroll");
  // `init` 里（挂载前）要求的位置在第一次布局后生效。
  await app.waitFor("text:row 40");
  const offset = async (want: number) => {
    await app.press("id:read");
    await app.waitFor(`text:offset=${want}`);
  };
  // `top` 就近露出：第 40 项在视口之后，贴末端（41×20 − 100）；之前的第 30 项贴顶。
  await offset(-720);
  await app.press("id:to30");
  await app.waitFor("text:row 30");
  await offset(-600);
  const cellAt = async () => {
    await app.press("id:clear");
    await app.press("id:cell12");
    await app.waitFor("text:hit=0", { state: "gone" });
    return line(app, "hit=");
  };
  const unscrolled = await cellAt();
  await app.scroll("text:cell 0", 200);
  const scrolled = await cellAt();
  expect(scrolled).not.toBe(unscrolled);

  // 卸载期间读到最后的位置,重挂回到原处。
  await app.press("id:toggle");
  await app.waitFor("text:row 30", { state: "gone" });
  await offset(-600);
  await app.press("id:toggle");
  await app.waitFor("text:row 30");
  await offset(-600);
  expect(await cellAt()).toBe(scrolled);

  // 卸载期间的请求在下次挂载时生效,后一个覆盖前一个。
  const whileHidden = async (requests: string[], row: number, want: number) => {
    await app.press("id:toggle");
    for (const request of requests) await app.press(`id:${request}`);
    await app.press("id:toggle");
    await app.waitFor(`text:row ${row}`);
    await offset(want);
  };
  await whileHidden(["to50"], 50, -920);
  // 在视口之前的项贴顶。
  await whileHidden(["bottom", "to10"], 10, -200);
  await whileHidden(["to10", "bottom"], 199, -3900);

  // 追加行后立即要求到底:落在新的最后一行。
  await app.press("id:grow");
  await app.waitFor("text:row 249");
  await offset(-4900);
});
