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

describe("自绘控件", () => {
  const drawn = () => start({}, { platform: "android" });
  const thumb = (id: string) => `id:${id} >> id:drawn-switch`;
  const checked = (app: App, selector: string) => app.accessibility(selector)?.checked;

  test("开关拖过半才切换，不采纳时不变", async () => {
    const app = await drawn();
    await app.drag(thumb("switch"), { x: -7 }, { hold: 200 });
    expect(checked(app, "id:switch")).toBe("true");
    await app.drag(thumb("switch"), { x: -18 }, { hold: 200 });
    expect(checked(app, "id:switch")).toBe("false");
    await app.drag(thumb("switch"), { x: 60 }, { hold: 200 });
    expect(checked(app, "id:switch")).toBe("true");
    await app.press(thumb("switch"));
    expect(checked(app, "id:switch")).toBe("false");

    await app.drag(thumb("switch-refused"), { x: -30 }, { hold: 200 });
    expect(app.texts("id:log")).toEqual(["refused"]);
    expect(checked(app, "id:switch-refused")).toBe("true");
  });

  test("停用的开关与分段拖不动", async () => {
    const app = await drawn();
    await app.press("id:lock");
    await app.drag(thumb("switch"), { x: -30 }, { hold: 200 });
    expect(checked(app, "id:switch")).toBe("true");
    await app.drag("role:radio[跟随系统]", { x: 240 }, { hold: 200 });
    expect(checked(app, "role:radio[跟随系统]")).toBe("true");
  });

  test("分段拖到别的项松手才选中，拖出去又拖回不算", async () => {
    const app = await drawn();
    const at = (name: string) => app.layout(`role:radio[${name}]`)!.x;
    const far = at("深色") - at("跟随系统");
    await app.dragAndHold("role:radio[跟随系统]", { x: far });
    expect(checked(app, "role:radio[跟随系统]")).toBe("true");
    await app.drop();
    await app.waitUntil(() => checked(app, "role:radio[深色]") === "true");

    await app.drag("role:radio[保持选中]", { x: at("选不上") - at("保持选中") }, { hold: 200 });
    expect(app.texts("id:log")).toEqual(["segment refused"]);
    expect(checked(app, "role:radio[保持选中]")).toBe("true");
  });

  test("按住步进器增减，松手才保存；到上限后不能再加", async () => {
    const app = await drawn();
    await app.press("label:增加 同时下载");
    expect(app.texts("id:log")).toEqual(["saved 4"]);
    await app.press("label:减少 同时下载");
    expect(app.texts("id:log")).toEqual(["saved 3"]);
    // 400 ms 开始连续增减，此后每 90 ms 一次。按 440 ms 正好加一次；longPress 固定按 500 ms，
    // 与 490 ms 的第二次只差不到一帧，结果会随帧对齐变化。
    await app.dragAndHold("label:增加 同时下载", { x: 0 }, { hold: 440 });
    expect(app.texts("id:log")).toEqual(["saved 3"]);
    // 松手才保存。
    await app.drop();
    expect(app.texts("id:log")).toEqual(["saved 4"]);
    await app.press("label:增加 同时下载");
    expect(app.texts("id:log")).toEqual(["saved 5"]);
    expect(app.enabled("label:增加 同时下载")).toBe(false);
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
