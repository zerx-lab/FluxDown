import type { MenuItem } from "nsh/desktop";
import { type App, describe, expect, open, test } from "nsh/test";
import { headerMenu } from "../ios/menus";
import type { ActionItem } from "../types";
import { systemMenu } from "./systemMenu";

const start = () => open("./fixtures/menus.tsx", { platform: "ios" });
const log = (app: App) => app.texts("id:log").join("");
/** 操作区让出的键盘高度，以及界面认为的键盘高度。 */
async function keyboardSeen(app: App, covered: number): Promise<{ lifted: number; typed: string | undefined }> {
  const height = () => app.layout("id:actions")?.height ?? 0;
  await app.setKeyboardHeight(0);
  const resting = height();
  await app.setKeyboardHeight(covered);
  return { lifted: height() - resting, typed: app.texts().find((text) => text.startsWith("键盘 ")) };
}

describe("iOS 系统菜单", () => {
  test("点按菜单：按分隔线分段，图标、勾选、危险标记与不可用的原因都交给系统", async () => {
    const app = await start();
    const menu = systemMenu(app, "id:tap");
    expect(menu.props()).toMatchObject({ title: "3 个任务", disabled: false, accessibilityLabel: "更多操作" });
    const section = (...items: object[]) => ({ id: "", label: "", inline: true, items });
    expect(menu.props().items).toEqual([
      section({ id: "select", label: "选择", icon: "checkmark.square" }, { id: "wide", label: "显示来源", checked: true }),
      section({ id: "pause", label: "全部暂停", icon: "pause" }),
      section({ id: "delete", label: "删除", icon: "trash", destructive: true }),
    ]);
    await app.press("切换连接");
    expect(menu.props().items[1]).toEqual(
      section({ id: "pause", label: "全部暂停", icon: "pause", subtitle: "重新连接后可用", disabled: true }),
    );
  });

  test("菜单开着时数据变了：执行那一项现在的动作；那一项已经没有时什么也不做", async () => {
    const app = await start();
    const menu = systemMenu(app, "id:tap");
    await app.press("切换连接");
    await menu.select("pause");
    expect(log(app)).toBe("暂停 离线");
    await app.press("全部完成");
    await menu.select("pause");
    expect(log(app)).toBe("暂停 离线");
  });

  test("触发件正在处理时，系统按钮一起停用", async () => {
    const app = await start();
    const menu = systemMenu(app, "id:tap");
    await app.press("开始处理");
    expect(menu.props().disabled).toBe(true);
  });

  test("长按交给系统，不再弹出自绘菜单，没有条目时也不弹空的；点按仍是行自己的动作", async () => {
    const app = await start();
    const drawn = () => app.count("role:menu");
    await app.longPress("a.iso");
    expect(drawn()).toBe(0);
    await app.press("全部完成");
    await app.longPress("a.iso");
    expect(drawn()).toBe(0);
    await app.press("a.iso");
    expect(log(app)).toBe("详情");
  });
});

describe("点按菜单带出的键盘高度", () => {
  test("没有输入框在输入时不算，操作区不升高", async () => {
    const app = await start();
    expect(await keyboardSeen(app, 301)).toEqual({ lifted: 0, typed: "键盘 0" });
  });

  test("输入框弹出的算到收起为止，之后的菜单又不算", async () => {
    const app = await start();
    await app.type("id:name", "a");
    expect(await keyboardSeen(app, 336)).toEqual({ lifted: 336, typed: "键盘 336" });
    // 焦点先离开，键盘后收起。
    await app.submit("id:name");
    expect(app.shows("键盘 336")).toBe(true);
    expect(await keyboardSeen(app, 301)).toEqual({ lifted: 0, typed: "键盘 0" });
  });

  test("先报键盘、后报焦点也算", async () => {
    const app = await start();
    await app.setKeyboardHeight(336);
    expect(app.shows("键盘 0")).toBe(true);
    await app.type("id:name", "a");
    expect(app.shows("键盘 336")).toBe(true);
  });

  test("Android 照实算，不看焦点", async () => {
    const app = await open("./fixtures/menus.tsx", { platform: "android" });
    expect(await keyboardSeen(app, 301)).toEqual({ lifted: 301, typed: "键盘 301" });
  });
});

test("标题栏菜单没有第二行：说明写成小标题，相邻几项相同时只写一次", () => {
  const item = (id: string, patch: Partial<ActionItem> = {}): ActionItem => ({ id, label: id, onSelect: () => {}, ...patch });
  const outline = (items: readonly MenuItem[]): unknown[] =>
    items.map((entry) => ("type" in entry ? "-" : entry.submenu ? [entry.label, ...outline(entry.submenu as MenuItem[])] : entry.label));
  const offline = { disabled: true, detail: "重新连接后可用" };
  expect(
    outline(
      headerMenu([
        "divider",
        item("选择"),
        item("全部暂停", offline),
        item("全部恢复", offline),
        item("清除", { detail: "3 个已完成" }),
        "divider",
        "divider",
        item("管理队列"),
        "divider",
      ]),
    ),
  ).toEqual(["选择", ["重新连接后可用", "全部暂停", "全部恢复"], ["3 个已完成", "清除"], "-", "管理队列"]);
});
