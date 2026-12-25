import { type App, describe, expect, open, type OpenOptions, test } from "nsh/test";
import { pageBy, positionOf, type SliderRange, stepBy, valueAt } from "../range";
import { formatTime, minuteChoices } from "../time";

const ALL = ["switch", "segmented", "slider", "stepper", "time"];

const start = (params: { controls?: string[] } = { controls: ALL }, options: OpenOptions = {}) =>
  open("./fixtures/systemControls.tsx", { platform: "ios", height: 1600, clock: {}, host: { params }, ...options });

const propsOf = (app: App, selector: string) => app.nativeProps(selector)?.props as Record<string, unknown>;
/** 最近一次送回控件的值。 */
const shown = (app: App, selector: string) => app.nativeCommands(selector)?.at(-1)?.args;

describe("开关", () => {
  const inner = (id: string) => `id:${id} >> id:system-switch`;

  test("拨动开关与点整行是同一个结果", async () => {
    const app = await start();
    expect(propsOf(app, inner("row"))).toMatchObject({ checked: true, enabled: true });

    await app.nativeEvent(inner("row"), "change", { checked: false });
    expect(app.accessibility("id:row")).toMatchObject({ role: "switch", label: "仅 Wi-Fi 下载", checked: "false" });
    expect(propsOf(app, inner("row")).checked).toBe(false);

    await app.press("id:row");
    expect(app.accessibility("id:row")?.checked).toBe("true");
    expect(propsOf(app, inner("row")).checked).toBe(true);
  });

  test("界面不采纳时把原值送回去", async () => {
    const app = await start();
    await app.nativeEvent(inner("switch-refused"), "change", { checked: false });
    expect(app.texts("id:log")).toEqual(["refused"]);
    expect(shown(app, inner("switch-refused"))).toEqual({ checked: true });
  });

  test("保存失败后控件跟着恢复", async () => {
    const app = await start();
    await app.nativeEvent(inner("row-failing"), "change", { checked: true });
    expect(propsOf(app, inner("row-failing")).checked).toBe(true);
    await app.wait(400);
    expect(propsOf(app, inner("row-failing")).checked).toBe(false);
  });

  test("停用时控件也停用；读屏只有外面一项", async () => {
    const app = await start();
    await app.press("id:lock");
    expect(propsOf(app, inner("row")).enabled).toBe(false);
    expect(app.accessibility("id:row")).toMatchObject({ disabled: true, children: [] });
  });
});

describe("分段", () => {
  test("选中后界面与控件一致，不采纳时回到原处", async () => {
    const app = await start();
    const mode = "label:外观";
    expect(propsOf(app, mode)).toMatchObject({ titles: ["跟随系统", "浅色", "深色"], selected: 0 });
    await app.nativeEvent(mode, "change", { selected: 2 });
    expect(propsOf(app, mode).selected).toBe(2);

    await app.nativeEvent("label:固定", "change", { selected: 1 });
    expect(app.texts("id:log")).toEqual(["segment refused"]);
    expect(shown(app, "label:固定")).toEqual({ selected: 0 });
  });

  test("文字放不下时换成竖排", async () => {
    const app = await start();
    await app.nativeEvent("label:排序", "measure", { width: 620 });
    expect(app.shows("text:Neueste Downloads zuerst")).toBe(true);
    await app.press("role:radio[Größte Dateien zuerst]");
    expect(app.accessibility("role:radio[Größte Dateien zuerst]")?.checked).toBe("true");
  });

  test("大字号直接竖排", async () => {
    const app = await start({ controls: ALL }, { fontScale: 1.6, height: 2400 });
    await app.press("role:radio[深色]");
    expect(app.accessibility("role:radio[深色]")?.checked).toBe("true");
  });
});

describe("滑杆与步进", () => {
  test("拖动时跟着变，松手报告一次最终值", async () => {
    const app = await start();
    await app.nativeEvent("id:slider", "change", { position: 0.5 });
    expect(app.shows("text:滑杆 33")).toBe(true);
    expect(app.texts("id:log")).toEqual(["-"]);
    await app.nativeEvent("id:slider", "end", { position: 1 });
    expect(app.texts("id:log")).toEqual(["end 64"]);
    // 控件停在格子上，不停在手指处。
    expect(shown(app, "id:slider")).toEqual({ position: 1 });
  });

  test("按住步进器只改显示，松手才保存", async () => {
    const app = await start();
    await app.nativeEvent("id:system-stepper", "change", { value: 4 });
    await app.nativeEvent("id:system-stepper", "change", { value: 5 });
    expect(app.accessibility("role:spinbutton[同时下载]")?.value).toBe("5");
    expect(app.texts("id:log")).toEqual(["-"]);
    await app.nativeEvent("id:system-stepper", "end", { value: 5 });
    expect(app.texts("id:log")).toEqual(["saved 5"]);
  });
});

describe("时刻", () => {
  test("开关决定设不设，关掉再开回到刚才的时刻", async () => {
    const app = await start();
    await app.nativeEvent("id:start-time", "change", { minutes: 7 * 60 + 30 });
    expect(propsOf(app, "id:start-time").minutes).toBe(450);
    await app.press("id:start-switch");
    expect(app.shows("id:start-time")).toBe(false);
    await app.press("id:start-switch");
    expect(propsOf(app, "id:start-time").minutes).toBe(450);
  });

  test("只读时写成文字，不出现选择器", async () => {
    const app = await start();
    await app.press("id:lock");
    expect(app.shows("id:start-time")).toBe(false);
    expect(app.shows("text:23:00")).toBe(true);
    expect(app.enabled("id:start-switch")).toBe(false);
  });

  test("没有系统控件时打开面板选", async () => {
    const app = await start({}, { platform: "android" });
    await app.press("id:stop");
    await app.press("id:hour-7");
    await app.press("id:minute-30");
    await app.press("设为 07:30");
    await app.waitFor("id:time-set", { state: "gone" });
    expect(app.shows("text:次日")).toBe(true);
  });
});

test("外壳没有说明时全部自绘", async () => {
  const app = await start({});
  await app.press("id:switch");
  expect(app.accessibility("id:switch")?.checked).toBe("false");
  await app.press("role:radio[深色]");
  expect(app.accessibility("role:radio[深色]")?.checked).toBe("true");
  expect(app.count("id:system-switch")).toBe(0);
});

describe("取值规则", () => {
  const linear: SliderRange = { min: 1, max: 64, step: 1, scale: "linear" };
  const speed: SliderRange = { min: 1, max: 10_000, step: 1, scale: "logarithmic" };

  test("位置与值来回换算，停在格子上", () => {
    expect([valueAt(linear, 0), valueAt(linear, 0.5), valueAt(linear, 1)]).toEqual([1, 33, 64]);
    expect([valueAt(speed, 0), valueAt(speed, 0.5), valueAt(speed, 1)]).toEqual([1, 100, 10_000]);
    expect(positionOf(speed, 100)).toBeCloseTo(0.5);
    expect(positionOf({ ...linear, min: 5, max: 5 }, 5)).toBe(0);
  });

  test("上限不在格子上也取得到，小数没有误差", () => {
    const range: SliderRange = { min: 0, max: 1, step: 0.3, scale: "linear" };
    expect([0.3, 0.62, 0.99].map((position) => valueAt(range, position))).toEqual([0.3, 0.6, 1]);
  });

  test("读屏一次走十分之一，格子大时至少一格", () => {
    expect(pageBy(linear, 1, 1)).toBe(7);
    expect(pageBy({ ...linear, min: 0, max: 3 }, 1, 1)).toBe(2);
    expect(pageBy(linear, 64, 1)).toBe(64);
    expect(stepBy({ min: 0, max: Number.POSITIVE_INFINITY, step: 1 }, 0, -1)).toBe(0);
  });

  test("时刻的写法与可选分钟", () => {
    expect([formatTime(null), formatTime(0), formatTime(1439)]).toEqual(["", "00:00", "23:59"]);
    expect(minuteChoices(7 * 60 + 3).slice(0, 3)).toEqual([0, 3, 5]);
  });
});
