import { type AccessibilityNode, type App, describe, expect, open, type OpenOptions, test } from "nsh/test";
import { systemItems } from "../ios/TabDock";

type Os = "ios" | "android";

const phone = (platform: Os, options: OpenOptions = {}) =>
  open("./fixtures/nav.tsx", { platform, safeArea: { top: 47, right: 0, bottom: 34, left: 0 }, ...options });

/** 读屏能到达的元素：「角色 名称」。 */
function spoken(app: App): string[] {
  const walk = (node: AccessibilityNode): string[] => [
    `${node.role ?? ""} ${node.name}${node.selected ? " 已选" : ""}`,
    ...node.children.flatMap(walk),
  ];
  const root = app.accessibility();
  return root ? walk(root) : [];
}

const reachesTabs = (app: App) => spoken(app).some((name) => name.startsWith("tab "));
const reachesNew = (app: App) => spoken(app).includes("button 新建下载");
const inset = (app: App) => Number(app.texts("id:inset")[0]);

for (const os of ["android", "ios"] as const) {
  describe(`Dock(${os})`, () => {
    test("切换与再点当前项都会回调", async () => {
      const app = await phone(os);
      await app.press("role:tab[设置]");
      expect(app.texts()).toContain("切到 settings");
      await app.press("role:tab[设置]");
      expect(app.texts()).toContain("再点 settings");
    });

    test("角标读得出：圆点说有新内容，数字说数量", async () => {
      const app = await phone(os);
      const names = spoken(app);
      expect(names).toContain("tab 下载 已选");
      expect(names).toContain("tab 订阅, 有新内容");
      expect(names).toContain("tab 设备, 2");
    });

    test("新建：点按直接新建", async () => {
      const app = await phone(os);
      await app.press("role:button[新建下载]");
      expect(app.texts()).toContain("新建");
    });

    test("二级页、多选与键盘弹出时离场，读屏也到不了", async () => {
      const app = await phone(os);
      await app.type("label:备注", "a");
      await app.setKeyboardHeight(300);
      expect(reachesTabs(app) || reachesNew(app)).toBe(false);
      await app.setKeyboardHeight(0);
      expect(reachesTabs(app) && reachesNew(app)).toBe(true);
      await app.press("进出多选");
      expect(reachesTabs(app) || reachesNew(app)).toBe(false);
      await app.press("进出多选");
      await app.press("进出二级页");
      expect(reachesTabs(app)).toBe(false);
      await app.press("进出二级页");
      expect(reachesTabs(app)).toBe(true);
    });

    test("四项与新建按钮在 320 宽、最大字号下都放得下且够大", async () => {
      const app = await phone(os, { width: 320, height: 480, fontScale: 1.6 });
      for (const name of ["role:tab[下载]", "role:tab[订阅, 有新内容]", "role:tab[设备, 2]", "role:tab[设置]", "role:button[新建下载]"]) {
        const box = app.layout(name);
        expect(box).toBeDefined();
        expect(Math.min(box!.width, box!.height)).toBeGreaterThanOrEqual(48);
        expect(box!.x + box!.width).toBeLessThanOrEqual(320);
      }
    });
  });

  test(`SideRail(${os})：竖排、可切换，新建在最上面`, async () => {
    const app = await open("./fixtures/nav.tsx", { platform: os, width: 1024, height: 768 });
    await app.press("role:tab[设置]");
    expect(app.texts()).toContain("切到 settings");
    const button = app.layout("role:button[新建下载]")!;
    const first = app.layout("role:tab[下载]")!;
    expect(button.y + button.height).toBeLessThanOrEqual(first.y);
  });
}

describe("Android 的底部栏", () => {
  test("按住滑到别的项，松手才选中，透镜随后收起", async () => {
    const app = await phone("android");
    const at = (name: string) => {
      const box = app.layout(name)!;
      return box.x + box.width / 2;
    };
    const far = at("role:tab[设置]") - at("role:tab[下载]");
    await app.dragAndHold("role:tab[下载]", { x: far });
    expect(app.texts()).not.toContain("切到 settings");
    expect(app.count("id:dock-lens")).toBe(1);
    await app.drop();
    await app.waitUntil(() => app.texts().includes("切到 settings"));
    expect(spoken(app)).toContain("tab 设置 已选");
    await app.waitUntil(() => app.count("id:dock-lens") === 0);
  });
  test("长按新建按钮给出菜单", async () => {
    const app = await phone("android");
    await app.longPress("role:button[新建下载]");
    await app.press("粘贴并下载");
    await app.waitUntil(() => app.texts().includes("粘贴并下载"));
  });

  test("总进度细线只在给出时出现，并读出任务与速度，不另占高度", async () => {
    const app = await phone("android");
    const before = inset(app);
    expect(app.count("role:progressbar")).toBe(0);
    await app.press("开始或停止传输");
    expect(spoken(app)).toContain("progressbar 3 个任务，12.4 MB/s");
    expect(inset(app)).toBe(before);
  });

  test("到底边的距离随本机导航条的高度变，始终隔开", async () => {
    const height = 844;
    for (const [bottom, gap] of [[0, 16], [16, 24], [24, 32], [34, 42], [48, 56]] as const) {
      const app = await phone("android", { width: 390, height, safeArea: { top: 24, right: 0, bottom, left: 0 } });
      const button = app.layout("role:button[新建下载]")!;
      expect(height - button.y - button.height).toBe(gap);
    }
  });

  test("Android 10 及以下键盘算在底部安全区里，同样离场", async () => {
    const app = await phone("android", { safeArea: { top: 24, right: 0, bottom: 300, left: 0 } });
    expect(reachesTabs(app)).toBe(false);
  });
});

describe("iOS 的底部三件", () => {
  test("系统菜单也会报告一块键盘：没有输入框在输入时，底部三件不离场", async () => {
    const app = await phone("ios");
    await app.press("开始或停止传输");
    const before = inset(app);
    await app.setKeyboardHeight(300);
    expect(reachesTabs(app) && reachesNew(app)).toBe(true);
    expect(app.count("id:transfer-capsule")).toBe(1);
    expect(inset(app)).toBe(before);
  });

  test("系统标签栏拿到系统图标与角标文字；画面写 99+ 时，读屏说真实的数量", async () => {
    expect(
      systemItems([
        { key: "a", label: "下载", icon: "download", badge: 0 },
        { key: "b", label: "订阅", icon: "rss", badge: true },
        { key: "c", label: "设备", icon: "monitor-smartphone", badge: 99 },
        { key: "d", label: "设置", icon: "settings", badge: 120 },
      ]),
    ).toEqual([
      { title: "下载", icon: "arrow.down.circle", selectedIcon: "arrow.down.circle.fill", badge: null },
      { title: "订阅", icon: "dot.radiowaves.up.forward", selectedIcon: undefined, badge: "" },
      { title: "设备", icon: "laptopcomputer.and.iphone", selectedIcon: undefined, badge: "99" },
      { title: "设置", icon: "gearshape", selectedIcon: "gearshape.fill", badge: "99+" },
    ]);
    const app = await phone("ios");
    await app.press("更多失败");
    expect(spoken(app)).toContain("tab 设备, 120");
  });

  test("新建按钮与标签栏的胶囊同高、同一条水平线", async () => {
    const app = await phone("ios");
    const button = app.layout("role:button[新建下载]")!;
    const tab = app.layout("role:tab[设置]")!;
    expect([button.y, button.height, button.width]).toEqual([tab.y, tab.height, tab.height]);
    expect(button.x).toBeGreaterThanOrEqual(tab.x + tab.width);
  });

  test("传输胶囊：有传输才出现，与标签栏同宽，列表多让出它的高度，点按回到下载页", async () => {
    const app = await phone("ios");
    const before = inset(app);
    expect(app.count("id:transfer-capsule")).toBe(0);
    await app.press("开始或停止传输");
    expect(app.texts()).toContain("3 个任务 · 12.4 MB/s");
    expect(spoken(app).filter((name) => name.includes("12.4 MB/s"))).toEqual(["button 3 个任务，12.4 MB/s"]);
    const capsule = app.layout("id:transfer-capsule")!;
    const first = app.layout("role:tab[下载]")!;
    const last = app.layout("role:tab[设置]")!;
    expect([capsule.x, capsule.x + capsule.width]).toEqual([first.x, last.x + last.width]);
    expect(capsule.y + capsule.height).toBeLessThan(first.y);
    expect(inset(app)).toBeGreaterThan(before + capsule.height);
    await app.press("id:transfer-capsule");
    expect(app.texts()).toContain("回到下载页");
    await app.press("开始或停止传输");
    await app.waitUntil(() => app.count("id:transfer-capsule") === 0);
    expect(inset(app)).toBe(before);
  });
});
