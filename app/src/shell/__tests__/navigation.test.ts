import { describe, expect, test } from "nsh/test";
import { sampleSelection } from "../../bridge/fake/samples";
import { openShell, type Shell } from "./harness";

const title = (text: string) => `role:header[${text}]`;

/** 等面板退场：退场动画结束后底下的页面才能操作。 */
const closed = ({ app }: Shell, text: string) => app.waitUntil(() => !app.shows(title(text)));

describe("标签与导航栈", () => {
  test("切换标签时，原标签停在离开时的二级页", async () => {
    const { app } = await openShell();
    await app.press("打开任务");
    await app.waitUntil(() => app.shows("再进一层"));
    // 二级页没有底部栏，从外部跳到别的标签再回来。
    await app.host.send("open", { target: "update" });
    await app.waitUntil(() => app.shows("设置项 update"));
    await app.back();
    await app.waitUntil(() => app.shows("role:tab[下载]"));
    await app.press("role:tab[下载]");
    await app.waitUntil(() => app.shows("再进一层"));
  });

  test("再点当前标签：单栏先回到根页，已在根页时列表回到顶部", async () => {
    const { app } = await openShell({ open: { width: 1024, height: 768 } });
    await app.press("role:tab[订阅]");
    await app.press("打开订阅源");
    await app.waitUntil(() => app.shows(title("订阅源 s1")));
    await app.press("role:tab[订阅]");
    await app.waitUntil(() => !app.shows(title("订阅源 s1")));

    await app.press("role:tab[设置]");
    const top = app.layout("text:设置首页")!.y;
    await app.scroll("text:设置首页", 500);
    expect(app.layout("text:设置首页")!.y).toBeLessThan(top);
    await app.press("role:tab[设置]");
    await app.waitUntil(() => app.layout("text:设置首页")!.y === top);
  });

  test("窗口变宽再变窄，留在同一页且输入还在", async () => {
    const { app } = await openShell({ open: { width: 1024, height: 768 } });
    await app.type("label:备注", "晚上再下");
    await app.press("打开任务");
    // 双栏：列表与详情同时可见。
    expect(app.shows("再进一层")).toBe(true);
    expect(app.shows("打开任务")).toBe(true);

    await app.setViewport(390, 844);
    await app.waitUntil(() => app.shows("再进一层"));
    await app.back();
    await app.waitUntil(() => app.shows("打开任务"));
    expect(app.value("label:备注")).toBe("晚上再下");
  });

  test("平板右栏里再进一层，返回后原来那页没有重来", async () => {
    const { app } = await openShell({ open: { width: 1024, height: 768 } });
    await app.press("打开任务");
    await app.type("label:草稿", "写了一半");
    await app.press("再进一层");
    await app.waitUntil(() => app.shows(title("任务组 g1")));
    await app.back();
    await app.waitUntil(() => app.shows(title("任务 t1")));
    expect(app.value("label:草稿")).toBe("写了一半");
  });

  for (const [name, open] of [
    ["手机", { width: 390, height: 844 }],
    ["平板", { width: 1024, height: 768 }],
  ] as const) {
    test(`${name}：原位换掉一页，垫在下面或在最上面都行，别的页不动`, async () => {
      const { app } = await openShell({ open });
      await app.press("打开任务");
      await app.press("再进一层");
      await app.waitUntil(() => app.shows(title("任务组 g1")));
      await app.type("label:草稿", "写了一半");
      await app.press("换成新编号");
      // `t1` 已经换走，再换一次没有反应。
      await app.press("换成新编号");
      expect(app.shows(title("任务组 g1"))).toBe(true);
      expect(app.value("label:草稿")).toBe("写了一半");

      await app.back();
      await app.waitUntil(() => app.shows(title("任务 t1+")));
      await app.press("换成新编号");
      expect(app.shows(title("任务 t1++"))).toBe(true);
      expect(app.shows(title("任务 t1+"))).toBe(false);

      await app.back();
      await app.waitUntil(() => app.texts().includes("选中 无"));
    });
  }

  test("平板：换掉右栏的页，列表的选中项跟着换", async () => {
    const { app, says } = await openShell({ open: { width: 1024, height: 768 } });
    await app.press("打开任务");
    expect(says("选中 t1")).toBe(true);
    await app.press("换成新编号");
    expect(says("选中 t1+")).toBe(true);
  });

  test("系统返回依次关闭面板、退出多选、离开二级页", async () => {
    const shell = await openShell();
    const { app } = shell;
    await app.press("进入多选");
    expect(app.shows("role:tab[下载]")).toBe(false);
    await app.press("连开两个面板");
    await app.waitUntil(() => app.shows(title("新建面板")));
    await app.back();
    await closed(shell, "新建面板");
    await app.waitUntil(() => app.shows(title("主机面板")));
    await app.back();
    await closed(shell, "主机面板");
    expect(app.shows("已选 1 项")).toBe(true);
    await app.back();
    expect(app.shows("已选 1 项")).toBe(false);
    expect(app.shows("role:tab[下载]")).toBe(true);
  });

  test("别的标签：系统返回先离开二级页，再回到下载", async () => {
    const { app } = await openShell();
    await app.press("role:tab[订阅]");
    await app.press("打开订阅源");
    await app.waitUntil(() => app.shows(title("订阅源 s1")));
    await app.back();
    await app.waitUntil(() => app.shows("打开订阅源"));
    expect(app.shows("打开任务")).toBe(false);
    await app.back();
    await app.waitUntil(() => app.shows("打开任务"));
  });

  const detours: [string, (shell: Shell) => Promise<void>][] = [
    [
      "切到后台",
      async ({ app }) => {
        await app.host.send("lifecycle", { visible: false });
        await app.host.send("lifecycle", { visible: true });
      },
    ],
    [
      "换到别的标签",
      async ({ app }) => {
        await app.press("role:tab[设置]");
        await app.press("role:tab[下载]");
      },
    ],
  ];
  for (const [name, detour] of detours) {
    test(`平板：${name}再回来，系统返回仍先退出多选，再关掉详情`, async () => {
      const shell = await openShell({ open: { width: 1024, height: 768 } });
      const { app, says } = shell;
      await app.press("打开任务");
      await app.press("进入多选");
      await detour(shell);
      await app.back();
      expect(app.shows("已选 1 项")).toBe(false);
      expect(says("选中 t1")).toBe(true);
      await app.back();
      expect(says("选中 无")).toBe(true);
    });
  }

  test("没有登记的页面与面板说明原因，并且能离开", async () => {
    const shell = await openShell();
    const { app } = shell;
    await app.press("打开未登记面板");
    await app.waitUntil(() => app.shows(title("此版本没有这项内容")));
    await app.back();
    await closed(shell, "此版本没有这项内容");
    await app.press("打开未登记页面");
    await app.waitUntil(() => app.shows(title("此版本没有这项内容")));
    await app.back();
    await app.waitUntil(() => app.shows("打开未登记页面"));
  });
});

describe("iOS 手机的底部三件", () => {
  const openPhone = () =>
    openShell({ params: { platform: "ios" }, open: { platform: "ios", safeArea: { top: 62, right: 0, bottom: 34, left: 0 } } });

  /** 点得到、读得到的标签、新建按钮与传输胶囊各有几个。 */
  const dock = ({ app }: Shell) => ({
    tabs: app.count("role:tab"),
    add: app.count("role:button[新建下载]"),
    capsule: app.count("role:button[/个任务/]"),
  });
  const ALL = { tabs: 4, add: 1, capsule: 1 };
  const NONE = { tabs: 0, add: 0, capsule: 0 };
  /** 转场与进出场放完之后才数得准。 */
  const settles = (shell: Shell, want: typeof ALL) =>
    shell.app.waitUntil(() => JSON.stringify(dock(shell)) === JSON.stringify(want));

  test("推入二级页、进入多选时一起离场，返回后一起回来", async () => {
    const shell = await openPhone();
    const { app } = shell;
    await app.press("role:tab[订阅]");
    await settles(shell, ALL);
    await app.press("打开订阅源");
    await app.waitUntil(() => app.shows("源网站"));
    await settles(shell, NONE);
    await app.back();
    await app.waitUntil(() => app.shows("打开订阅源"));
    await settles(shell, ALL);
    await app.press("role:tab[下载]");
    await app.press("进入多选");
    await settles(shell, NONE);
  });

  test("传输胶囊不出现在下载页；别的标签页各只有一份，点按回到下载页", async () => {
    const shell = await openPhone();
    const { app } = shell;
    const withoutCapsule = { ...ALL, capsule: 0 };
    await settles(shell, withoutCapsule);
    for (const tab of ["订阅", "设备", "设置"]) {
      await app.press(`role:tab[${tab}]`);
      await settles(shell, ALL);
    }
    await app.press("role:button[/个任务/]");
    await app.waitUntil(() => app.shows("打开任务"));
    await settles(shell, withoutCapsule);
  });

  test("短提示停在传输胶囊上方，不重叠", async () => {
    const shell = await openPhone();
    const { app } = shell;
    await app.press("role:tab[订阅]");
    await settles(shell, ALL);
    await app.host.send("notify.completed", { hostId: "local", taskId: "t9", fileName: "a.iso" });
    await app.waitUntil(() => app.shows("role:button[查看]"));
    const action = app.layout("role:button[查看]")!;
    const capsule = app.layout("id:transfer-capsule")!;
    expect(action.y + action.height).toBeLessThan(capsule.y);
  });
});

describe("盖满窗口的页", () => {
  const tablet = { width: 1024, height: 768, clock: {} };
  const phone = { width: 390, height: 844, clock: {} };

  test("宽屏盖住侧栏与双栏，返回后两栏原样", async () => {
    const { app } = await openShell({ open: tablet });
    await app.press("打开任务");
    await app.type("label:草稿", "写了一半");
    await app.press("打开网页");
    await app.waitUntil(() => app.shows("第一个网页"));
    expect(app.layout("id:web-content")).toMatchObject({ x: 0, y: 24, width: 1024 });
    const toolbar = app.layout("id:web-toolbar")!;
    expect(toolbar.y + toolbar.height).toBe(768);
    expect(["打开任务", "再进一层", "role:tab[下载]"].filter((text) => app.shows(text))).toEqual([]);

    await app.back();
    await app.waitUntil(() => app.shows("role:tab[下载]"));
    expect(app.shows("打开任务")).toBe(true);
    expect(app.value("label:草稿")).toBe("写了一半");
  });

  test("手机横屏同样盖住侧栏；侧栏、页面与它都让开两侧的刘海区", async () => {
    const safeArea = { top: 0, right: 44, bottom: 21, left: 44 };
    const { app } = await openShell({ open: { width: 667, height: 375, clock: {}, safeArea } });
    expect(app.layout("role:tab[下载]")!.x).toBeGreaterThanOrEqual(44);
    const rail = app.layout("id:side-rail")!;
    expect(rail).toMatchObject({ x: 0, width: 44 + 88 });
    expect(app.layout("text:打开网页")!.x).toBeGreaterThanOrEqual(rail.width);

    await app.press("打开网页");
    await app.waitUntil(() => app.shows("第一个网页"));
    expect(app.shows("role:tab[下载]")).toBe(false);
    expect(app.layout("id:web-content")).toMatchObject({ x: 44, y: 0, width: 667 - 88 });
    await app.back();
    await app.waitUntil(() => app.shows("role:tab[下载]"));
  });

  test("从它里面打开的页叠在上面，右栏不变", async () => {
    const { app } = await openShell({ open: tablet });
    await app.press("打开任务");
    await app.press("打开网页");
    await app.press("查看任务");
    await app.waitUntil(() => app.shows(title("任务 t2")));
    expect(app.shows("role:tab[下载]")).toBe(false);
    await app.press("role:button[返回]");
    await app.waitUntil(() => app.shows("第一个网页"));
    await app.back();
    await app.waitUntil(() => app.shows(title("任务 t1")));
    expect(app.shows("打开任务")).toBe(true);
  });

  for (const [name, open] of [["手机", phone], ["平板", tablet]] as const) {
    test(`${name}：返回先交给页面处理，再离开`, async () => {
      const { app } = await openShell({ open });
      await app.press("打开网页");
      await app.press("点链接");
      await app.back();
      expect(app.shows("第一个网页")).toBe(true);
      await app.back();
      await app.waitUntil(() => app.shows("打开网页"));
    });

    test(`${name}：提示条让开页面自带的工具栏`, async () => {
      const { app } = await openShell({ open });
      await app.press("打开网页");
      await app.press("复制网址");
      await app.waitUntil(() => app.shows("已复制"));
      const shown = app.layout("text:已复制")!;
      expect(shown.y + shown.height).toBeLessThan(app.layout("id:web-toolbar")!.y);
    });
  }

  test("单栏的订阅标签里也只有一份视图，返回后原来那页没有重来", async () => {
    const { app } = await openShell({ open: tablet });
    await app.press("role:tab[订阅]");
    await app.press("打开订阅源");
    await app.type("label:草稿", "写了一半");
    await app.press("源网站");
    await app.waitUntil(() => app.shows("第一个网页"));
    expect(app.shows("网页视图 1 个")).toBe(true);
    expect(app.layout("id:web-content")).toMatchObject({ x: 0, width: 1024 });
    await app.back();
    await app.waitUntil(() => app.shows("role:tab[订阅]"));
    expect(app.value("label:草稿")).toBe("写了一半");
  });

  for (const [tab, opener] of [["下载", "打开网页"], ["订阅", "源网站"]] as const) {
    test(`窗口来回变宽窄，仍在最上面且只有一份视图：${tab}`, async () => {
      const { app } = await openShell({ open: tablet });
      await app.press(`role:tab[${tab}]`);
      if (tab === "订阅") await app.press("打开订阅源");
      await app.press(opener);
      await app.press("点链接");
      for (const [width, height] of [[390, 844], [1024, 768], [390, 844], [667, 375], [375, 667]] as const) {
        await app.setViewport(width, height);
        await app.waitUntil(() => app.shows("第二个网页"));
        expect(app.shows("网页视图 1 个")).toBe(true);
        expect(app.layout("id:web-content")).toMatchObject({ x: 0, width });
      }
      await app.back();
      await app.back();
      await app.waitUntil(() => app.shows(opener));
    });
  }
});

describe("盖满窗口的页全应用只有一份", () => {
  for (const [name, width, height] of [["手机", 390, 844], ["平板", 1024, 768]] as const) {
    test(`${name}：再次打开时退回到它，去掉上面的页`, async () => {
      const { app } = await openShell({ open: { width, height, clock: {} } });
      await app.press("打开网页");
      await app.press("点链接");
      await app.press("查看任务");
      await app.press("来源网页");
      // 还是原来那一份：停在离开时的第二个网页。
      await app.waitUntil(() => app.shows("第二个网页"));
      await app.back();
      await app.back();
      await app.waitUntil(() => app.shows("打开网页"));
      expect(app.shows("role:tab[下载]")).toBe(true);
    });

    test(`${name}：在别的标签打开时切回它所在的标签`, async () => {
      const { app } = await openShell({ open: { width, height, clock: {} } });
      await app.press("打开网页");
      await app.press("点链接");
      await app.host.send("open", { target: "update" });
      await app.waitUntil(() => app.shows("说明网页"));
      await app.press("说明网页");
      await app.waitUntil(() => app.shows("第二个网页"));
      expect(app.shows("说明网页")).toBe(false);
    });
  }
});

describe("全局面板", () => {
  test("一次一个：前一个退场后才出现下一个", async () => {
    const shell = await openShell();
    const { app } = shell;
    await app.press("连开两个面板");
    await app.waitUntil(() => app.shows(title("新建面板")));
    expect(app.shows(title("主机面板"))).toBe(false);
    await app.press("提交");
    await app.waitUntil(() => app.shows(title("主机面板")));
    expect(app.shows(title("新建面板"))).toBe(false);
  });

  test("选择请求按到达顺序弹出，答复后自动换下一个", async () => {
    const shell = await openShell();
    const { app, fake } = shell;
    fake.core().daemon(
      { type: "selectionPending", data: sampleSelection("甲") },
      { type: "selectionPending", data: sampleSelection("乙") },
    );
    await app.waitUntil(() => app.shows(title("画质 甲")));
    await app.press("选第一项");
    await app.waitUntil(() => app.shows(title("画质 乙")));
    expect(fake.argsOf("daemon.selection.resolve")).toEqual([
      { requestId: "sel-甲", outcome: { kind: "hls", index: 0 } },
    ]);
  });

  test("别处答复后面板自动关闭", async () => {
    const shell = await openShell();
    const { app, fake } = shell;
    fake.core().daemon({ type: "selectionPending", data: sampleSelection("甲") });
    await app.waitUntil(() => app.shows(title("画质 甲")));
    fake.core().daemon({ type: "selectionResolved", data: { requestId: "sel-甲" } });
    await closed(shell, "画质 甲");
  });

  test("划走等于稍后处理：不再自动弹出，可以找回", async () => {
    const shell = await openShell();
    const { app, fake } = shell;
    fake.core().daemon(
      { type: "selectionPending", data: sampleSelection("甲") },
      { type: "selectionPending", data: sampleSelection("乙") },
    );
    await app.waitUntil(() => app.shows(title("画质 甲")));
    await app.back();
    await closed(shell, "画质 甲");
    await app.wait(300);
    expect(app.shows(title("画质 乙"))).toBe(false);
    await app.press("找回选择");
    await app.waitUntil(() => app.shows(title("画质 甲")));
  });
});
