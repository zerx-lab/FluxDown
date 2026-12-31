import { afterEach, describe, expect, test } from "bun:test";
import { FloatButton, pickVideo, placeButton, type Video } from "./float";

const rect = (left: number, top: number, width: number, height: number) => ({
  left,
  top,
  width,
  height,
  right: left + width,
  bottom: top + height,
});
const viewport = { width: 400, height: 800 };

function video(box = rect(0, 100, 400, 225), patch: Partial<Video> = {}): Video {
  return {
    el: { isConnected: true, getBoundingClientRect: () => box, closest: () => null } as unknown as HTMLMediaElement,
    tag: "video",
    playing: true,
    lastPlayedAt: 1000,
    ...patch,
  };
}

describe("挑选与摆放", () => {
  const pick = (list: Video[], now = 2000) => pickVideo(list, viewport, now, () => false);

  test("太小、没播过、滚出屏幕、被排除的不显示", () => {
    expect(pick([video(rect(0, 0, 100, 60))])).toBeNull();
    expect(pick([video(undefined, { playing: false, lastPlayedAt: 0 })])).toBeNull();
    expect(pick([video(rect(0, -200, 400, 225))])).toBeNull();
    expect(pick([video(undefined, { tag: "audio" })])).toBeNull();
    expect(pickVideo([video()], viewport, 2000, () => true)).toBeNull();
  });

  test("正在播放的优先于刚暂停的；暂停太久的不算", () => {
    const playing = video(rect(0, 400, 200, 120));
    const paused = video(undefined, { playing: false, lastPlayedAt: 1900 });
    expect(pick([paused, playing])).toBe(playing);
    expect(pick([paused])).toBe(paused);
    expect(pick([paused], 1900 + 10 * 60_000)).toBeNull();
  });

  test("右上角，避开顶部控件条，放不下就不放", () => {
    expect(placeButton(rect(0, 100, 400, 225), viewport, 0)).toEqual({ x: 352, y: 108 });
    expect(placeButton(rect(0, 100, 400, 225), viewport, 60)).toEqual({ x: 352, y: 160 });
    expect(placeButton(rect(0, -50, 400, 225), viewport, 0)).toEqual({ x: 352, y: 8 });
    expect(placeButton(rect(0, 100, 400, 90), viewport, 60)).toBeNull();
  });
});

describe("按钮", () => {
  const globals = globalThis as Record<string, unknown>;
  const names = ["window", "document", "navigator", "requestAnimationFrame"];
  const before = names.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));
  afterEach(() =>
    names.forEach((name, index) => {
      const descriptor = before[index];
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else delete globals[name];
    }),
  );

  function setup() {
    const timers = new Map<number, () => void>();
    const listeners = new Map<string, (event: unknown) => void>();
    const styles = new Map<string, string>();
    let id = 0;
    const element = () => ({
      style: { cssText: "", setProperty: (name: string, value: string) => styles.set(name, value) },
      isConnected: true,
      setAttribute() {},
      append() {},
      attachShadow: () => ({ append() {} }),
    });
    let host: unknown;
    const document = {
      visibilityState: "visible",
      fullscreenElement: null,
      documentElement: { append() {} },
      createElement: (tag: string) => {
        const made = element();
        if (tag === "fluxdown-float") host = made;
        return made;
      },
      createElementNS: element,
      addEventListener: (type: string, listener: () => void) => listeners.set(`document:${type}`, listener),
    };
    const window = {
      innerWidth: 400,
      innerHeight: 800,
      addEventListener: (type: string, listener: () => void) => listeners.set(type, listener),
      removeEventListener: (type: string) => listeners.delete(type),
      setTimeout: (run: () => void) => (timers.set(++id, run), id),
      clearTimeout: (timer: number) => timers.delete(timer),
    };
    for (const [name, value] of Object.entries({ window, document, navigator: { language: "zh-CN" }, requestAnimationFrame: (run: () => void) => run() })) {
      Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
    }
    const videos: Video[] = [];
    const tapped: HTMLMediaElement[] = [];
    const button = new FloatButton({ videos: () => videos, excluded: () => false, insets: () => [], tap: (el) => tapped.push(el) });
    return { button, videos, tapped, timers, listeners, styles, document, host: () => host };
  }

  test("没有视频时不建节点不留定时器；淡出与页面隐藏后也不留", () => {
    const page = setup();
    page.button.update();
    expect(page.timers.size).toBe(0);
    expect(page.host()).toBeUndefined();

    page.videos.push({ ...video(), lastPlayedAt: Date.now() });
    page.button.update();
    expect(page.styles.get("opacity")).toBe("1");
    expect(page.timers.size).toBe(1);
    [...page.timers.values()][0]();
    expect(page.styles.get("opacity")).toBe("0");
    expect(page.listeners.has("scroll")).toBe(false);

    // 淡出后状态变化不把它叫回来，碰视频才出现。
    page.timers.clear();
    page.button.update();
    expect(page.timers.size).toBe(0);
    page.listeners.get("pointerdown")?.({ type: "pointerdown", target: {}, clientX: 10, clientY: 150 });
    expect(page.styles.get("opacity")).toBe("1");

    page.document.visibilityState = "hidden";
    page.listeners.get("document:visibilitychange")?.({});
    expect(page.timers.size).toBe(0);
    expect(page.styles.get("opacity")).toBe("0");
  });

  test("点按钮拿到当前视频，事件不传给网页", () => {
    const page = setup();
    const playing = { ...video(), lastPlayedAt: Date.now() };
    page.videos.push(playing);
    page.button.update();
    let stopped = 0;
    let prevented = 0;
    const event = (type: string, target: unknown) => ({
      type,
      target,
      stopImmediatePropagation: () => stopped++,
      preventDefault: () => prevented++,
    });
    page.listeners.get("touchstart")?.(event("touchstart", page.host()));
    page.listeners.get("click")?.(event("click", page.host()));
    expect([stopped, prevented, page.tapped]).toEqual([2, 1, [playing.el]]);
    page.listeners.get("click")?.(event("click", {}));
    expect([stopped, page.tapped.length]).toEqual([2, 1]);
  });
});
