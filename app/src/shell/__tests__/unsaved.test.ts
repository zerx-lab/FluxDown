// 没保存的内容：每条离开的路都先问，同意才走。保存完成后只关掉保存的那一页。
import { describe, expect, test } from "nsh/test";
import { createFakeHost } from "../../bridge/fake/host";
import { openFixture, type ScreenOptions, type Shell } from "./harness";

const phone: ScreenOptions = { width: 390, height: 844 };
const tablet: ScreenOptions = { width: 1024, height: 768 };
const title = (text: string) => `role:header[${text}]`;

/** 从书房 NAS 的设置页开始。 */
async function openSettings(screen: ScreenOptions) {
  const fake = createFakeHost({ currentId: "nas" });
  const shell = await openFixture(fake, "./fixtures/unsaved.tsx", screen);
  const { app } = shell;
  const asked: string[] = [];
  await app.press("role:tab[设置]");
  return {
    ...shell,
    asked,
    /** 之后的询问都按这个按钮。 */
    answer: (label: string) =>
      app.onDialog((dialog) => {
        asked.push(dialog.message ?? "");
        return label;
      }),
    /** 在后台换主机；没有经过点按。 */
    switchTo: (hostId: string) => app.host.send("test.switchHost", hostId),
  };
}

describe("离开有没保存内容的页", () => {
  const ways: { name: string; screen: ScreenOptions; leave: (shell: Shell) => Promise<void>; arrived: string }[] = [
    { name: "手机：系统返回", screen: phone, leave: ({ app }) => app.back(), arrived: title("设置页") },
    { name: "平板：点左栏的另一项", screen: tablet, leave: ({ app }) => app.press("外观"), arrived: title("设置项 appearance") },
    {
      name: "平板：点通知打开别的页",
      screen: tablet,
      leave: ({ app }) => app.host.send("open", { target: "update" }),
      arrived: title("设置项 update"),
    },
  ];
  for (const { name, screen, leave, arrived } of ways) {
    test(`${name}：没有改动直接离开；有改动先问，留下时内容还在`, async () => {
      const shell = await openSettings(screen);
      const { app, asked, answer } = shell;
      answer("继续编辑");
      await app.press("推送目标");
      await leave(shell);
      await app.waitFor(arrived);
      expect(asked).toEqual([]);

      await app.press("推送目标");
      await app.type("id:address", "https://a.example");
      await leave(shell);
      await app.waitUntil(() => asked.length > 0);
      expect(asked).toEqual(["离开后，「推送目标」里填写的内容不会保留。"]);
      expect(app.value("id:address")).toBe("https://a.example");

      answer("放弃");
      await leave(shell);
      await app.waitFor("id:address", { state: "gone" });
      await app.waitFor(arrived);
      expect(asked).toHaveLength(2);
    });
  }
});

test("手机：插件跳到订阅列表时，正在编辑的页先问，同意后回到列表", async () => {
  const { app, asked, answer } = await openSettings(phone);
  await app.press("role:tab[订阅]");
  await app.press("过滤规则");
  await app.type("id:address", "https://a.example");
  await app.press("查看说明");
  answer("继续编辑");
  await app.host.send("test.showFeeds", null);
  await app.waitUntil(() => asked.length === 1);
  expect(app.shows(title("说明"))).toBe(true);
  answer("放弃");
  await app.host.send("test.showFeeds", null);
  await app.waitFor("id:address", { state: "gone" });
  await app.waitFor(title("订阅页"));
  expect(asked).toHaveLength(2);
});

describe("后台换好主机时有没保存的内容", () => {
  for (const [name, screen] of [["手机", phone], ["平板", tablet]] as const) {
    test(`${name}：先问；留下时主机与内容都不变，同意才换`, async () => {
      const { app, fake, asked, answer, switchTo, says, until } = await openSettings(screen);
      await app.press("推送目标");
      await app.type("id:address", "https://a.example");
      answer("留在「书房 NAS」");
      await switchTo("local");
      await app.waitUntil(() => asked.length > 0 && fake.sessions("local") === 0);
      expect(asked).toEqual(["已连上「本机」。现在切换会丢掉「推送目标」里没保存的内容。"]);
      expect(app.value("id:address")).toBe("https://a.example");
      expect(fake.argsOf("hosts.setCurrent")).toEqual([]);

      answer("切换");
      await switchTo("local");
      await until("编辑 本机");
      expect(app.value("id:address")).toBe("");
      // 问过了，不再说一遍。
      expect(says("没有保存")).toBe(false);
    });
  }

  test("面板里的内容同样先问，关闭面板也先问", async () => {
    const { app, fake, asked, answer, switchTo } = await openSettings(phone);
    await app.press("打开编辑面板");
    await app.type("id:site", "example.com");
    answer("留在「书房 NAS」");
    await switchTo("local");
    await app.waitUntil(() => asked.length > 0 && fake.sessions("local") === 0);
    expect(asked).toEqual(["已连上「本机」。现在切换会丢掉「网站规则」里没保存的内容。"]);
    answer("继续编辑");
    await app.back();
    await app.waitUntil(() => asked.length === 2);
    await app.drag("id:site", { y: 400 });
    await app.waitUntil(() => asked.length === 3);
    expect(app.value("id:site")).toBe("example.com");
    answer("放弃");
    await app.back();
    await app.waitFor("id:site", { state: "gone" });
  });

  test("点通知去别的主机：同意切换后面板直接关闭，不再问第二次", async () => {
    const { app, asked, answer } = await openSettings(phone);
    await app.press("打开编辑面板");
    await app.type("id:site", "example.com");
    answer("切换");
    await app.host.send("open", { target: "downloads", hostId: "local" });
    await app.waitFor("id:site", { state: "gone" });
    await app.waitFor(title("下载页"));
    expect(asked).toEqual(["已连上「本机」。现在切换会丢掉「网站规则」里没保存的内容。"]);
  });

  const editors = [
    { place: "页面", open: "推送目标", field: "id:address", what: "推送目标" },
    { place: "面板", open: "打开编辑面板", field: "id:site", what: "网站规则" },
  ];
  for (const { place, open, field, what } of editors) {
    test(`原来的主机被移除，没得选：换到本机后说明${place}里丢了什么`, async () => {
      const { app, asked, answer, until } = await openSettings(phone);
      answer("继续编辑");
      await app.press(open);
      await app.type(field, "https://a.example");
      await app.host.send("test.removeHost", "nas");
      await until(`「${what}」里的内容没有保存：应用已换到「本机」。`);
      expect(asked).toEqual([]);
    });
  }
});

describe("保存完成后关闭本页", () => {
  test("平板：等答复时去了别的标签，那里打开的页不受影响", async () => {
    const { app, asked, answer } = await openSettings(tablet);
    answer("继续编辑");
    await app.press("role:tab[下载]");
    await app.press("打开任务");
    await app.press("role:tab[设置]");
    await app.press("推送目标");
    await app.type("id:address", "https://a.example");
    await app.press("保存");
    await app.press("role:tab[下载]");
    await app.host.send("test.saved", null);
    expect(app.shows(title("任务 t1"))).toBe(true);
    await app.press("role:tab[设置]");
    await app.waitUntil(() => !app.shows("id:address"));
    expect(asked).toEqual([]);
  });

  test("手机：上面盖着别的页时只去掉自己", async () => {
    const { app } = await openSettings(phone);
    await app.press("推送目标");
    await app.press("保存");
    await app.press("查看说明");
    await app.waitFor(title("说明"));
    await app.host.send("test.saved", null);
    expect(app.shows(title("说明"))).toBe(true);
    await app.back();
    await app.waitFor(title("设置页"));
    expect(app.shows("id:address")).toBe(false);
  });
});
