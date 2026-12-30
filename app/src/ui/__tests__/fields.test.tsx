import { type App, describe, expect, open, test } from "nsh/test";
import { bestUnit, type NumberUnit, toBase, toShown } from "../units";
import { systemMenu } from "./systemMenu";

const start = (platform: "ios" | "android" = "ios") => open("./fixtures/fields.tsx", { platform });

/** 清空后重新输入。 */
async function fill(app: App, selector: string, text: string): Promise<void> {
  await app.clear(selector);
  await app.type(selector, text);
}

const KB: NumberUnit = { key: "kb", label: "KB/s", factor: 1024 };
const MB: NumberUnit = { key: "mb", label: "MB/s", factor: 1024 * 1024 };

describe("单位换算", () => {
  test("选能无损显示的最大单位", () => {
    expect(bestUnit([KB, MB], 8 * MB.factor)).toBe(MB);
    expect(bestUnit([KB, MB], 1.5 * MB.factor)).toBe(MB);
    // 1100 KB = 1.07421875 MB，两位小数写不准。
    expect(bestUnit([KB, MB], 1100 * 1024)).toBe(KB);
    expect(bestUnit([KB, MB], 300)).toBe(KB);
    expect(bestUnit([MB, KB], null)).toBe(MB);
  });

  test("往返换算不产生尾数", () => {
    expect(toShown(toBase(0.3, MB), MB)).toBe(0.3);
    expect(toBase(1.1, KB)).toBe(1126);
    const ratio: NumberUnit = { key: "", label: "", factor: 1, decimals: 1 };
    expect(toBase(1.5, ratio)).toBe(1.5);
  });
});

describe("NumberField", () => {
  test("显示合适的单位，输入按当前单位换算，离开时只提交一次", async () => {
    const app = await start();
    expect(app.value("id:speed")).toBe("8");
    expect(app.shows("role:button[限速 单位 MB/s]")).toBe(true);
    await fill(app, "id:speed", "10");
    expect(app.texts()).toContain(`限速 ${10 * MB.factor}`);
    expect(app.texts()).toContain("提交 []");
    await app.submit("id:speed");
    expect(app.texts()).toContain(`提交 [${10 * MB.factor}]`);
    await app.type("id:threads", "1");
    expect(app.texts()).toContain(`提交 [${10 * MB.factor}]`);
  });

  test("换单位保留输入的数字", async () => {
    const app = await start("android");
    await fill(app, "id:speed", "10");
    await app.press("role:button[限速 单位 MB/s]");
    await app.press("KB/s");
    await app.waitUntil(() => app.texts().includes(`限速 ${10 * KB.factor}`));
    expect(app.value("id:speed")).toBe("10");
  });

  test("iOS 从系统菜单换单位，按钮的名称随之更新", async () => {
    const app = await start();
    const unit = systemMenu(app);
    await fill(app, "id:speed", "10");
    expect(unit.props().accessibilityLabel).toBe("限速 单位 MB/s");
    await unit.select("kb");
    expect(app.texts()).toContain(`限速 ${10 * KB.factor}`);
    expect(unit.props().accessibilityLabel).toBe("限速 单位 KB/s");
  });

  test("输入中途不因数值相等而换单位", async () => {
    const app = await start("android");
    await app.press("role:button[限速 单位 MB/s]");
    await app.press("KB/s");
    await fill(app, "id:speed", "1024");
    expect(app.value("id:speed")).toBe("1024");
    expect(app.shows("role:button[限速 单位 KB/s]")).toBe(true);
  });

  test("外部改动后按新值重选单位；清空是 null 而不是 0", async () => {
    const app = await start();
    await fill(app, "id:speed", "10");
    await app.press("外部改成 512 KB/s");
    expect(app.value("id:speed")).toBe("512");
    expect(app.shows("role:button[限速 单位 KB/s]")).toBe(true);
    await app.clear("id:speed");
    expect(app.texts()).toContain("限速 null");
  });

  test("离开输入框时夹到范围内", async () => {
    const app = await start();
    await fill(app, "id:threads", "999");
    await app.submit("id:threads");
    expect(app.texts()).toContain("线程 64");
    expect(app.value("id:threads")).toBe("64");
  });
});

test("autoFocus 的数字框出现后直接接收输入", async () => {
  const app = await start();
  await app.press("切换编辑");
  await app.keyboard.press("7");
  expect(app.value("id:in-place")).toBe("7");
});

describe("离开才保存的输入框", () => {
  const editing = async () => {
    const app = await start();
    await app.press("切换编辑");
    return app;
  };

  test("输入中不保存；回车保存一次，去掉首尾空白，没有改动不保存", async () => {
    const app = await editing();
    await fill(app, "id:commit-name", " 新名称 ");
    expect(app.texts()).toContain("已保存 ");
    await app.submit("id:commit-name");
    await app.type("id:commit-limit", "");
    expect(app.texts()).toContain("已保存 名称=新名称");
    expect(app.value("id:commit-name")).toBe("新名称");
    await fill(app, "id:commit-name", "新名称");
    await app.submit("id:commit-name");
    expect(app.texts()).toContain("已保存 名称=新名称");
  });

  test("没有失焦就离开页面，仍然保存", async () => {
    const app = await editing();
    await fill(app, "id:commit-name", "离开前");
    await app.press("切换编辑");
    expect(app.texts()).toContain("已保存 名称=离开前");
  });

  test("数字超出范围：说明原因、不保存，输入留在框里；再改动说明就收起", async () => {
    const app = await editing();
    await fill(app, "id:commit-port", "70000");
    expect(app.shows("应在 1 到 65535 之间")).toBe(false);
    await app.submit("id:commit-port");
    expect(app.shows("应在 1 到 65535 之间")).toBe(true);
    expect(app.value("id:commit-port")).toBe("70000");
    expect(app.texts()).toContain("已保存 ");

    await fill(app, "id:commit-port", "7000");
    expect(app.shows("应在 1 到 65535 之间")).toBe(false);
    await app.submit("id:commit-port");
    expect(app.texts()).toContain("已保存 端口=7000");
  });

  test("范围用能准确显示的单位写", async () => {
    const app = await editing();
    await fill(app, "id:commit-floor", "32");
    await app.submit("id:commit-floor");
    expect(app.shows("不能小于 64 KB/s")).toBe(true);
  });

  test("清空：0 有含义就存 0，没有就说明必须填", async () => {
    const app = await editing();
    await app.clear("id:commit-limit");
    await app.submit("id:commit-limit");
    expect(app.texts()).toContain("已保存 并发=0");
    expect(app.value("id:commit-limit")).toBe("");

    await app.clear("id:commit-port");
    await app.submit("id:commit-port");
    expect(app.shows("请填写数字")).toBe(true);
    expect(app.texts()).toContain("已保存 并发=0");
  });

  test("丢掉没保存的输入：恢复已保存的值，离开时也不保存", async () => {
    const app = await editing();
    await fill(app, "id:commit-port", "70000");
    await app.press("用回原来的端口");
    expect(app.value("id:commit-port")).toBe("6800");
    await app.press("切换编辑");
    expect(app.texts()).toContain("已保存 ");
  });
});

describe("文字框", () => {
  test("密钥默认遮住，可以切换显示", async () => {
    const app = await start();
    await app.press("role:button[显示内容]");
    expect(app.shows("role:button[隐藏内容]")).toBe(true);
  });

  test("遮住的多行内容：界面与读屏都没有，按下显示才能改；重新打开后又遮住", async () => {
    const app = await start();
    const exposed = () => (JSON.stringify(app.accessibility()) + app.texts().join()).includes("hunter2");
    await app.press("切换编辑");
    expect(app.shows("label:请求头, 已隐藏")).toBe(true);
    expect(exposed()).toBe(false);
    await app.press("role:button[显示内容 请求头]");
    expect(app.value("id:headers")).toBe("X-Token: hunter2");
    await fill(app, "id:headers", "X-Token: hunter2!");
    expect(app.value("id:headers")).toBe("X-Token: hunter2!");

    await app.press("切换编辑");
    await app.press("切换编辑");
    expect(app.shows("id:headers")).toBe(false);
    expect(exposed()).toBe(false);
  });

  test("搜索框有内容时可以一键清空", async () => {
    const app = await start();
    await app.press("role:button[清除 搜索任务]");
    expect(app.texts()).toContain("搜索 []");
    expect(app.shows("role:button[清除 搜索任务]")).toBe(false);
  });

  test("拼音还没上屏时清空：组合结束，输入框与表单都是空的", async () => {
    const app = await start();
    await app.compose("label:搜索任务", "ni hao");
    await app.press("role:button[清除 搜索任务]");
    expect(app.texts()).toContain("搜索 []");
    expect(app.value("label:搜索任务")).toBe("");
    // 组合已经结束，再打的字从头开始。
    await app.type("label:搜索任务", "abc");
    expect(app.texts()).toContain("搜索 [abc]");
  });

  test("错误写在框下并让读屏知道", async () => {
    const app = await start();
    await app.clear("label:密钥");
    expect(app.shows("不能为空")).toBe(true);
  });
});
