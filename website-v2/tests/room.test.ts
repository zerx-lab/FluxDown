import { describe, expect, test } from "bun:test";
import { createSwr } from "@/lib/api-cache";
import { ROOM_WINDOW_DAYS, coffeeCups, issueKind, rainfall, roomAt, windowStart, type RoomPayload } from "@/lib/room";
import { findTracks, inOrder, shuffle } from "@/lib/room-music";
import { AnimationClip, Group, Object3D, Plane, Quaternion, Ray, Vector3 } from "three";
import { Cat } from "@/components/room/engine/cat";
import { CLEARANCE, Walker, isClear, plan, type Point } from "@/components/room/engine/path";
import { wrap } from "@/components/room/engine/paper-art";
import { Papers, STACKS, scatter, type Obstacle, type ThrowResult } from "@/components/room/engine/papers";
import { createShared } from "@/components/room/engine/shading";
import { BASKET, CHAIR, HAUNTS, SPOTS, isFree } from "@/components/room/engine/space";
import { commitText, inputText, pressKey, type TypingSink } from "@/components/room/typing";
import { Swing } from "@/components/room/engine/swing";
import { DEFAULT_TONE, pickTone } from "@/components/room/engine/tone";
import { Terminal, type RoomAction } from "@/components/room/engine/terminal";

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
/** 北京时间 2026-12-24 14:00 */
const NOON = Date.parse("2026-12-24T06:00:00Z");

function payload(partial: Partial<RoomPayload> = {}): RoomPayload {
  return {
    generatedAt: NOON,
    repo: { name: "o/r", url: "https://github.com/o/r", stars: 0, forks: 0, watchers: 0, openIssues: 0, openPrs: 0 },
    issues: [],
    prs: [],
    runs: [],
    commits: [],
    lastCommit: null,
    languages: [],
    release: null,
    contributors: [],
    ...partial,
  };
}

const run = (scheduled: boolean) => ({ id: 1, name: "CI", title: "", url: "", queued: false, scheduled });
const pr = (updatedAt: number, closedAt: number | null = null) => ({ n: 1, title: "", author: null, draft: false, lines: 1, openedAt: NOON - 9 * DAY, updatedAt, closedAt });

test("歌单重新洗牌:一首不少,刚播完的不会马上重播", () => {
  // random 接近 1 时洗牌不改变顺序,刚播完的 1 会落在开头
  expect(shuffle([1, 2, 3], 1, () => 0.999)).toEqual([2, 3, 1]);
  expect(shuffle([1], 1)).toEqual([1]);
});

test("顺序播放:从正在放的下一首接着放,绕回来以它自己收尾", () => {
  expect(inOrder([1, 2, 3, 4], 2)).toEqual([3, 4, 1, 2]);
  expect(inOrder([1, 2, 3], 3)).toEqual([1, 2, 3]);
});

test("找歌:歌名与歌手都能搜,多个词都要命中", () => {
  const track = (id: number, name: string, artist: string) => ({ id, name, artist, cover: "", seconds: 1 });
  const tracks = [track(1, "Blue Sky", "Ann"), track(2, "月亮船", "王英姿"), track(3, "Blue", "Bob")];
  const ids = (query: string) => findTracks(tracks, query).map(({ id }) => id);
  expect(ids("  ")).toEqual([1, 2, 3]);
  expect(ids("BLUE bob")).toEqual([3]);
  expect(ids("英姿")).toEqual([2]);
  expect(ids("nobody")).toEqual([]);
});

test("封面取色:鲜艳的小块胜过大片灰,黑白封面用默认色", () => {
  const pixels = (...runs: [count: number, r: number, g: number, b: number][]) => runs.flatMap(([count, r, g, b]) => Array.from({ length: count }, () => [r, g, b, 255]).flat());
  const [r, g, b] = pickTone(pixels([80, 60, 60, 64], [20, 20, 40, 220]));
  expect(b).toBeGreaterThan(0.9);
  expect(Math.max(r, g)).toBeLessThan(0.5);
  const red = pickTone(pixels([10, 230, 10, 20]));
  expect(red[0]).toBeGreaterThan(0.9);
  expect(Math.max(red[1], red[2])).toBeLessThan(0.5);
  expect(pickTone(pixels([50, 0, 0, 0], [50, 250, 250, 250]))).toEqual(DEFAULT_TONE);
});

describe("人物状态", () => {
  test("有 Actions 在跑就是在工作,定时任务不算", () => {
    expect(roomAt(payload({ runs: [run(false)] }), NOON, true).mood).toBe("building");
    expect(roomAt(payload({ runs: [run(true)] }), NOON, true).mood).toBe("phone");
  });

  test("刚提交或 PR 刚更新在写代码;放着没动的 PR 不算", () => {
    expect(roomAt(payload({ commits: [NOON - HOUR] }), NOON, true).mood).toBe("coding");
    expect(roomAt(payload({ prs: [pr(NOON - HOUR)] }), NOON, true).mood).toBe("coding");
    expect(roomAt(payload({ prs: [pr(NOON - DAY)] }), NOON, true).mood).toBe("phone");
  });

  test("没动静时白天玩手机、北京时间凌晨睡觉,深夜有提交则没睡", () => {
    const night = Date.parse("2026-12-23T19:30:00Z"); // 北京 03:30
    expect(roomAt(payload(), night, true).mood).toBe("sleeping");
    expect(roomAt(payload({ commits: [night - HOUR] }), night, true).mood).toBe("coding");
    expect(roomAt(payload(), Date.parse("2026-12-24T01:00:00Z"), true).mood).toBe("phone"); // 北京 09:00
  });
});

describe("回放帧", () => {
  test("只包含当时打开的 issue / PR,且不带实时 Actions", () => {
    const at = NOON - 5 * DAY;
    const issue = (n: number, openedAt: number, closedAt: number | null) => ({ n, title: "", kind: "bug" as const, comments: 0, openedAt, closedAt });
    const data = payload({
      issues: [issue(1, at - DAY, null), issue(2, at - DAY, at + HOUR), issue(3, at - DAY, at - HOUR), issue(4, at + HOUR, null)],
      prs: [pr(at, at - HOUR)],
      runs: [run(false)],
    });
    const frame = roomAt(data, at, false);
    expect(frame.issues.map((i) => i.n)).toEqual([1, 2]);
    expect(frame.prs).toEqual([]);
    expect(frame.runs).toEqual([]);
    expect(frame.closed).toBe(1);
  });

  test("提交前一小时已在写,之后的提交不计入当时的数字", () => {
    const at = NOON - 3 * DAY;
    const frame = roomAt(payload({ commits: [at + HOUR / 2] }), at, false);
    expect(frame.mood).toBe("coding");
    expect(frame.commitsToday).toBe(0);
  });

  test("按北京时间分日,窗口含今天共 30 天", () => {
    const start = windowStart(NOON);
    expect(new Date(start).toISOString()).toBe("2026-11-24T16:00:00.000Z");
    // 23:59 与次日 00:00 分属两天;窗口之前的提交丢弃
    const midnight = start + DAY;
    const { daily, dayIndex, commitsToday } = roomAt(payload({ commits: [start - 1, midnight - 1, midnight, NOON] }), NOON, true);
    expect(daily.slice(0, 2)).toEqual([1, 1]);
    expect([dayIndex, commitsToday, daily.length]).toEqual([ROOM_WINDOW_DAYS - 1, 1, ROOM_WINDOW_DAYS]);
  });
});

test("issue 分类:bug 优先于需求,只认完整标签名", () => {
  expect(issueKind(["enhancement", "bug"])).toBe("bug");
  expect(issueKind(["bot:fix", "debug"])).toBe("other");
  expect(issueKind(["Enhancement"])).toBe("idea");
});

test("咖啡杯:没提交就没有,桌面放得下为止", () => {
  expect([0, 1, 5, 6, 400].map(coffeeCups)).toEqual([0, 1, 1, 2, 6]);
});

test("雨量只看 24 小时内的 bug", () => {
  const issue = (kind: "bug" | "idea", hoursAgo: number, n: number) => ({ n, title: "", kind, comments: 0, openedAt: NOON - hoursAgo * HOUR, closedAt: null });
  const rain = (issues: RoomPayload["issues"]) => rainfall(roomAt(payload({ issues }), NOON, true));
  expect(rain([issue("bug", 25, 1), issue("idea", 1, 2)])).toBe(0);
  expect(rain([issue("bug", 23, 1)])).toBeGreaterThan(0);
  expect(rain(Array.from({ length: 40 }, (_, i) => issue("bug", 1, i)))).toBe(1);
});

test("标题断行:长串硬切、超行截断,每行都不超宽", () => {
  const measure = (s: string) => [...s].reduce((sum, c) => sum + (c > "\x7f" ? 2 : 1), 0);
  for (const text of ["fix: 下载完成后 https://example.com/a/very/long/path/that/never/ends/file.iso 仍显示 0%", "短", "supercalifragilisticexpialidocious", "🐛 emoji 开头的标题 with words"]) {
    const lines = wrap(text, 16, 3, measure);
    expect(lines.length).toBeLessThanOrEqual(3);
    for (const line of lines) expect(measure(line)).toBeLessThanOrEqual(16);
  }
  expect(wrap("", 16, 3, measure)).toEqual([]);
});

test("纸的落点稳定,不压家具也不出屋", () => {
  for (let n = 1; n <= 3000; n++) {
    const at = scatter(n);
    expect(scatter(n)).toEqual(at);
    expect(isFree(at.x, at.z, 0.02)).toBe(true);
  }
});

describe("拿起与扔出", () => {
  // 印刷画布与物理无关:给一个什么都不画的 2D 上下文
  const context = new Proxy({}, { get: (_, key) => (key === "measureText" ? (s: string) => ({ width: s.length * 8 }) : key === "canvas" ? { width: 1, height: 1 } : () => undefined), set: () => true });
  Object.assign(globalThis, { document: { createElement: () => ({ width: 1, height: 1, getContext: () => context }) } });

  const issue = (n: number) => ({ n, title: "t", kind: "idea" as const, comments: 0, openedAt: 0, closedAt: null });
  const FACE = new Quaternion();

  function setup(count: number, obstacles: Obstacle[] = []) {
    const results: ThrowResult[] = [];
    const papers = new Papers(createShared(), "o/r", { kind: { bug: "", idea: "", other: "" }, open: "", meta: () => "" }, (result) => results.push(result));
    const list = Array.from({ length: count }, (_, i) => issue(i + 1));
    const show = (open: typeof list, instant: boolean) => papers.apply({ ...roomAt(payload(), NOON, true), issues: open }, instant);
    show(list, true);
    let time = 0;
    const run = (seconds: number, dt = 1 / 60) => {
      for (const until = time + seconds; time < until; time += dt) papers.update(dt, time, null, null, obstacles, false, SPOTS.room.at);
    };
    run(3);
    const loose = [...papers.items.values()].find((item) => item.loose);
    if (!loose) throw new Error("no loose sheet");
    /** 拿到 `from` 停稳,沿 `to` 带一下松手 */
    const toss = (from: Vector3, to = from, n = loose.issue.n) => {
      expect(papers.grab(n)).toBe(true);
      papers.drag(from, FACE);
      run(0.8);
      papers.drag(to, FACE);
      run(0.05);
      return papers.drop("throw", SPOTS.room.at, obstacles);
    };
    return { papers, results, run, toss, loose, show, list };
  }

  test("没关的 issue 扔进纸篓会弹出来,展开并回到原处", () => {
    const { results, run, toss, loose } = setup(40);
    const home = loose.home.clone();
    toss(new Vector3(BASKET.x, 1.3, BASKET.z));
    run(8);
    expect(results).toEqual(["reject"]);
    expect(loose.crumple).toBeLessThan(0.02);
    expect(loose.at.distanceTo(home)).toBeLessThan(0.02);
  });

  test("砸到人会弹开并只在空地落脚", () => {
    const head = { at: new Vector3(-0.8, 1.25, -1.2), r: 0.15, result: "hit" as const };
    const { results, run, toss, loose } = setup(40, [head]);
    // 从侧面用力甩向头部
    expect(toss(new Vector3(0.3, 1.2, -1.2), new Vector3(-0.35, 1.25, -1.2))).toBe(true);
    run(8);
    expect(results).toContain("hit");
    expect(isFree(loose.home.x, loose.home.z, 0.05)).toBe(true);
    expect(loose.at.distanceTo(loose.home)).toBeLessThan(0.02);
  });

  describe("站在屋里朝目标扔", () => {
    const eye = SPOTS.room.at;
    const head: Obstacle = { at: new Vector3(-0.81, 1.22, -1.1), r: 0.15, result: "hit" };
    const chest: Obstacle = { at: new Vector3(-0.81, 0.9, -1.13), r: 0.22, result: "hit" };
    const cat: Obstacle = { at: new Vector3(0.4, 0.2, 0.3), r: 0.13, result: "cat" };
    /** 头和身上的后果都是 "hit":测其中一个时把另一个挪到镜头背后,才知道砸中的是哪个 */
    const BEHIND = new Vector3(2.3, 1.2, 1.6);
    const everyone = [head, chest, cat];
    const headOnly = [head, { ...chest, at: BEHIND }, cat];
    const chestOnly = [{ ...head, at: BEHIND }, chest, cat];
    const basket = new Vector3(BASKET.x, BASKET.h, BASKET.z);

    /** 与 Stage.grab 相同:手只在过抓取点、正对镜头的平面里动;`share` = 拖到离目标还差多少就松手 */
    function fling(aim: Vector3, share: number, dt: number, obstacles: Obstacle[]) {
      const room = setup(40, obstacles);
      const { papers, loose, run, results } = room;
      const forward = SPOTS.room.look.clone().sub(eye).normalize();
      const near = loose.at.clone().lerp(eye, 0.28);
      const plane = new Plane().setFromNormalAndCoplanarPoint(forward.negate(), near);
      const over = new Ray(eye, aim.clone().sub(eye).normalize()).intersectPlane(plane, new Vector3());
      if (!over) throw new Error("target is behind the hand");
      expect(papers.grab(loose.issue.n)).toBe(true);
      papers.drag(near, FACE);
      run(0.5, dt);
      for (let i = 1; i <= 6; i++) {
        papers.drag(near.clone().lerp(over, (i / 6) * share), FACE);
        run(0.02, 1 / 60);
      }
      const thrown = papers.drop("throw", eye, obstacles);
      run(8, dt);
      return { thrown, results };
    }

    for (const dt of [1 / 60, 1 / 20]) {
      for (const [name, aim, result, obstacles] of [["头", head.at, "hit", headOnly], ["身上", chest.at, "hit", chestOnly], ["猫", cat.at, "cat", everyone], ["纸篓", basket, "reject", everyone]] as const) {
        test(`拖到${name}上松手就砸中(${Math.round(1 / dt)} fps)`, () => {
          const { thrown, results } = fling(aim, 1, dt, obstacles);
          expect(thrown).toBe(true);
          expect(results[0]).toBe(result);
        });
      }
      test(`朝人甩,没拖到就松手也砸中(${Math.round(1 / dt)} fps)`, () => {
        expect(fling(head.at, 0.7, dt, everyone).results[0]).toBe("hit");
      });
    }

    test("慢慢放在空地上不会飞向谁", () => {
      const { papers, loose, run, results } = setup(40, everyone);
      papers.grab(loose.issue.n);
      papers.drag(new Vector3(1, 0.5, -1), FACE);
      run(1);
      expect(papers.drop("throw", eye, everyone)).toBe(false);
      run(8);
      expect(results).toEqual([]);
    });
  });

  /** 从地毯上方朝左甩:落点是一片空地 */
  const HURL = [new Vector3(1.3, 1.1, 0.2), new Vector3(1, 1.1, 0.2)] as const;

  test("从摞里抽出来扔的纸团落在哪就留在哪,并报出那个落点", () => {
    const { papers, run, toss } = setup(40);
    const sheet = [...papers.items.values()].find((item) => !item.loose);
    if (!sheet) throw new Error("no piled sheet");
    const landed: { at: Vector3; ball: boolean }[] = [];
    papers.onFloor = (at, ball) => landed.push({ at: at.clone(), ball });
    expect(toss(...HURL, sheet.issue.n)).toBe(true);
    run(8);
    expect(landed.length).toBe(1);
    expect(landed[0].ball).toBe(true);
    expect(isFree(landed[0].at.x, landed[0].at.z, 0.05)).toBe(true);
    expect(Math.hypot(sheet.at.x - landed[0].at.x, sheet.at.z - landed[0].at.z)).toBeLessThan(0.02);
  });

  test("只是点了一下:手抖几毫米也回原处", () => {
    const { papers, run, loose } = setup(40);
    const home = loose.home.clone();
    expect(papers.grab(loose.issue.n)).toBe(true);
    papers.drag(loose.at.clone().add(new Vector3(0.02, 0.05, 0.01)), FACE);
    run(0.1);
    expect(papers.drop("tap", SPOTS.room.at, [])).toBe(false);
    expect(loose.home).toEqual(home);
    run(3);
    expect(loose.at.distanceTo(home)).toBeLessThan(0.02);
  });

  test("风暴刚散、还没轮到的纸也能抓来扔", () => {
    const { papers, run, toss } = setup(40);
    papers.arrange("storm");
    run(1);
    papers.arrange("scatter");
    // 编号最小的排在最后,等得最久
    const landed: Vector3[] = [];
    papers.onFloor = (at) => landed.push(at.clone());
    expect(toss(...HURL, 1)).toBe(true);
    run(8);
    expect(landed.length).toBe(1);
    expect(HURL[1].x - landed[0].x).toBeGreaterThan(1);
  });

  test("往任何方向猛甩都留在屋里", () => {
    const { run, toss, loose } = setup(40);
    for (const to of [new Vector3(9, 1, 0), new Vector3(-9, 1, 0), new Vector3(0, 9, 0), new Vector3(0, 1, 9), new Vector3(0, 1, -9)]) {
      toss(new Vector3(0.5, 1.2, 0.4), to);
      for (let i = 0; i < 6 * 60; i++) {
        run(1 / 60);
        const { x, y, z } = loose.at;
        // 弹簧回位会略微压过头,容许 2 厘米
        if (!(Math.abs(x) < 2.6 && Math.abs(z) < 2.3 && y > -0.02 && y < 2.75)) throw new Error(`第 ${i} 帧出屋:${x}, ${y}, ${z}`);
      }
    }
  });

  test("收拾后全部成摞,关闭的 issue 离场", () => {
    const { papers, run, show, list } = setup(240);
    papers.arrange("stack");
    run(5);
    const spots = new Set([...papers.items.values()].map(({ at }) => `${Math.round(at.x * 5)},${Math.round(at.z * 5)}`));
    expect(spots.size).toBeLessThan(40);
    show(list.slice(0, 2), false);
    run(1.5);
    expect([...papers.items.keys()].sort()).toEqual([1, 2]);
  });
});

describe("终端", () => {
  const data = payload({
    repo: { name: "o/r", url: "https://github.com/o/r", stars: 7, forks: 0, watchers: 0, openIssues: 1, openPrs: 1 },
    issues: [{ n: 5, title: "Crash on Start", kind: "bug", comments: 0, openedAt: 0, closedAt: null }],
    prs: [pr(NOON)],
  });
  function boot() {
    const actions: RoomAction[] = [];
    const terminal = new Terminal(() => ({ payload: data, frame: roomAt(data, NOON, true) }), (action) => actions.push(action));
    const enter = (text: string) => {
      const from = terminal.lines.length;
      for (const char of text) terminal.key(char);
      terminal.key("Enter");
      return terminal.lines.slice(from + 1).map((line) => line.text).join("\n");
    };
    return { actions, terminal, enter };
  }

  test("open 区分 issue 与 PR,编号不存在则不打开", () => {
    const { actions, enter } = boot();
    enter("open #5");
    enter("open 1");
    expect(actions).toEqual([
      { do: "open", url: "https://github.com/o/r/issues/5" },
      { do: "open", url: "https://github.com/o/r/pull/1" },
    ]);
    expect(enter("open 99")).toContain("no open item");
    expect(enter("open")).toContain("no open item");
    expect(actions.length).toBe(2);
  });

  test("按关键词查 issue,大小写不敏感;未知命令给提示", () => {
    const { enter } = boot();
    expect(enter("issues CRASH")).toContain("#5");
    expect(enter("issues nothing")).toContain("nothing matches");
    expect(enter("rm -rf /")).toContain("command not found: rm");
    expect(enter("constructor")).toContain("command not found");
    for (const usual of ["ls", "pwd", "ifconfig", "git status"]) expect(enter(usual)).not.toContain("command not found");
  });

  test("上箭头找回上一条命令", () => {
    const { terminal, enter } = boot();
    enter("status");
    terminal.key("ArrowUp");
    expect(terminal.input).toBe("status");
    terminal.key("ArrowDown");
    expect(terminal.input).toBe("");
  });
});
describe("被碰后的摆动", () => {
  test("从静止平滑荡起并停下;来回蹭不会越荡越大", () => {
    const swing = new Swing(5.2, 1.3);
    let last = 0;
    let peak = 0;
    let jump = 0;
    for (let i = 0; i < 60 * 8; i++) {
      // 前两秒光标一直在边缘进进出出
      if (i < 120 && i % 3 === 0) swing.nudge();
      swing.update(1 / 60, false);
      jump = Math.max(jump, Math.abs(swing.value - last));
      peak = Math.max(peak, Math.abs(swing.value));
      last = swing.value;
    }
    expect(peak).toBeGreaterThan(0.3);
    expect(peak).toBeLessThan(1.2);
    expect(jump).toBeLessThan(0.12);
    expect(Math.abs(swing.value)).toBeLessThan(0.01);
  });
});

describe("猫走路", () => {
  const DT = 1 / 60;
  const at = (points: readonly (readonly [number, number])[]) => points.map(([x, z]) => new Vector3(x, 0, z));
  /** 各种状态下他的膝、踝、趾,左右各一;从真实模型里量出来的 */
  const LEGS = {
    coding: at([[-0.94, -1.52], [-0.68, -1.51], [-0.94, -1.55], [-0.68, -1.5], [-0.96, -1.69], [-0.66, -1.64]]),
    phone: at([[-0.44, -0.95], [-0.62, -0.76], [-0.34, -0.86], [-0.76, -0.84], [-0.22, -0.8], [-0.69, -0.72]]),
    building: at([[-0.83, -1.55], [-0.58, -1.47], [-0.82, -1.59], [-0.59, -1.44], [-0.8, -1.73], [-0.53, -1.57]]),
    sleeping: at([[-0.74, -1.54], [-0.51, -1.42], [-0.66, -1.76], [-0.41, -1.54], [-0.64, -1.89], [-0.31, -1.63]]),
  };
  /** 椅子转过的角度,与 person.ts 的 POSE 一致 */
  const TURNS = { coding: 0, building: 0.28, sleeping: 0.5, phone: 2.35 };
  /** 绕他的转轴再转 `by` */
  const swivel = ({ x, z }: Point, by: number): Point => {
    const dx = x - CHAIR.x;
    const dz = z - CHAIR.z - 0.03;
    return { x: CHAIR.x + dx * Math.cos(by) - dz * Math.sin(by), z: CHAIR.z + 0.03 + dx * Math.sin(by) + dz * Math.cos(by) };
  };
  const gap = (at: Point, legs: readonly Point[]) => Math.min(...legs.map((leg) => Math.hypot(at.x - leg.x, at.z - leg.z)));
  /** 路线上第一处走不过去的地方 */
  function firstHit(from: Point, points: readonly Point[], legs: readonly Point[]): Point | null {
    let a = from;
    for (const b of points) {
      const count = Math.ceil(Math.hypot(b.x - a.x, b.z - a.z) / 0.005);
      for (let i = 0; i <= count; i++) {
        const at = { x: a.x + ((b.x - a.x) * i) / Math.max(1, count), z: a.z + ((b.z - a.z) * i) / Math.max(1, count) };
        if (!isClear(at.x, at.z, legs, 0)) return at;
      }
      a = b;
    }
    return null;
  }
  /** 几乎没挪窝(半秒不到 12 厘米),却先往一边猛转、再往另一边猛转的次数。跑动中绕过椅角的 S 弯不算 */
  function flips(headings: readonly number[], trail: readonly Point[]): number {
    const span = Math.round(0.25 / DT);
    let count = 0;
    for (let i = span; i + span < headings.length; i++) {
      const before = headings[i] - headings[i - span];
      const after = headings[i + span] - headings[i];
      if (Math.abs(before) < 0.5 || Math.abs(after) < 0.5 || before * after > 0) continue;
      if (Math.hypot(trail[i + span].x - trail[i - span].x, trail[i + span].z - trail[i - span].z) > 0.12) continue;
      count += 1;
      i += span;
    }
    return count;
  }

  test("爱待的地方都空着,不压纸摞;椅子从任何姿势转到任何姿势,脚都扫不到", () => {
    const moods = ["coding", "building", "sleeping", "phone"] as const;
    for (const [x, z] of HAUNTS) {
      expect(isFree(x, z, 0.24)).toBe(true);
      for (const [px, y, pz] of STACKS) if (y < 0.1) expect(Math.hypot(x - px, z - pz)).toBeGreaterThanOrEqual(0.3);
      for (const from of moods) {
        for (const to of moods) {
          // 转身和换腿的快慢不同,各自走到哪一步都要算
          for (let turned = 0; turned <= 20; turned++) {
            for (let posed = 0; posed <= 5; posed++) {
              const turn = TURNS[from] + ((TURNS[to] - TURNS[from]) * turned) / 20;
              const legs = LEGS[from].map((leg, i) => {
                const a = swivel(leg, turn - TURNS[from]);
                const b = swivel(LEGS[to][i], turn - TURNS[to]);
                return { x: a.x + ((b.x - a.x) * posed) / 5, z: a.z + ((b.z - a.z) * posed) / 5 };
              });
              expect(gap({ x, z }, legs)).toBeGreaterThanOrEqual(0.35);
            }
          }
        }
      }
    }
  });

  test("从椅子一侧绕到另一侧,避开伸出来的脚", () => {
    const from = { x: -1.7, z: -1.2 };
    const to = { x: 0.3, z: -0.4 };
    const legs = LEGS.phone;
    const { points, exact } = plan(from, to, legs);
    expect(exact).toBe(true);
    expect(points[points.length - 1]).toEqual(to);
    expect(points.length).toBeGreaterThan(1);
    expect(firstHit(from, points, legs)).toBeNull();
  });

  test("任意两处之间都走得通,不切角、不蹭脚", () => {
    for (const legs of Object.values(LEGS)) {
      for (const [x, z] of HAUNTS) {
        for (const [toX, toZ] of HAUNTS) {
          const { points, exact } = plan({ x, z }, { x: toX, z: toZ }, legs);
          expect(exact).toBe(true);
          expect(firstHit({ x, z }, points, legs)).toBeNull();
        }
      }
    }
  });

  test("目标在椅子底下:停在够得着的边上", () => {
    const from = { x: 0.3, z: 0 };
    const to = { x: -0.81, z: -1.1 };
    const { points, exact } = plan(from, to, LEGS.coding);
    const end = points[points.length - 1];
    expect(exact).toBe(false);
    expect(firstHit(from, points, LEGS.coding)).toBeNull();
    expect(Math.hypot(end.x - to.x, end.z - to.z)).toBeLessThan(0.65);
  });

  test("起点已经被脚压住:先走到空地,再去目标", () => {
    const legs = LEGS.phone;
    const walker = new Walker(-0.25, -0.6, 0);
    expect(isClear(walker.at.x, walker.at.z, legs, 0)).toBe(false);
    const { points } = plan(walker.at, { x: 0.35, z: 0.1 }, legs);
    expect(isClear(points[0].x, points[0].z, legs, 0)).toBe(true);
    walker.head(0.35, 0.1, legs);
    let time = 0;
    while (time < 6 && walker.follow(DT, legs, 0, 0.04) !== "arrived") time += DT;
    expect(time).toBeLessThan(6);
    expect(Math.hypot(walker.at.x - 0.35, walker.at.z - 0.1)).toBeLessThan(0.05);
  });

  test("走一趟:按时到,不折返,每一帧都站在空地上", () => {
    const legs = LEGS.phone;
    for (const run of [0, 1]) {
      const walker = new Walker(-1.7, -1.2, -Math.PI / 2);
      const headings: number[] = [];
      const trail: Point[] = [];
      walker.head(0.3, -0.4, legs);
      let progress = "moving";
      for (let time = 0; time < 9 && progress === "moving"; time += DT) {
        progress = walker.follow(DT, legs, run, 0.04);
        headings.push(walker.heading);
        trail.push({ x: walker.at.x, z: walker.at.z });
        expect(isClear(walker.at.x, walker.at.z, legs, -1e-6)).toBe(true);
      }
      expect(progress).toBe("arrived");
      expect(flips(headings, trail)).toBe(0);
    }
  });

  /** 只有骨头的猫:行为与走位不需要网格。随机数固定,结果可重复 */
  function boot(seed: number) {
    const scene = new Group();
    const add = (parent: Object3D, name: string, x: number, y: number, z: number): Object3D => {
      const bone = new Object3D();
      bone.name = name;
      bone.position.set(x, y, z);
      parent.add(bone);
      return bone;
    };
    const root = add(scene, "root", 0, 0.37, -0.08);
    const hips = add(root, "hips", 0, -0.03, 0.03);
    let spine = root;
    for (const name of ["spine2", "spine_03", "spine_04", "chest"]) spine = add(spine, name, 0, 0, 0.11);
    const head = add(add(spine, "neck2", 0, 0.1, 0.02), "head", 0, 0.08, 0.03);
    let tail = root;
    for (const name of ["tail1", "tail2", "tail3", "tail4"]) tail = add(tail, name, 0, 0.05, -0.07);
    for (const [side, x] of [["L", 0.06], ["R", -0.06]] as const) {
      add(head, `ear.${side}_01`, x, 0.08, 0);
      for (const [end, parent] of [["front", spine], ["rear", hips]] as const) {
        add(add(add(add(parent, `${end}Upr.${side}`, x, 0, 0), `${end}Lwr.${side}`, 0, -0.15, 0.02), `${end}Horselink.${side}`, 0, -0.1, -0.04), `${end}Foot.${side}`, 0, -0.07, 0.02);
      }
    }
    const cat = new Cat({ scene, clips: [new AnimationClip("walk", 1, []), new AnimationClip("run", 1, [])] }, createShared());
    const original = Math.random;
    let state = seed;
    const camera = new Vector3(1.5, 1.33, -0.42);
    const step = (legs: readonly Vector3[], still = false) => {
      Math.random = () => (state = (state * 48271) % 2147483647) / 2147483647;
      try {
        cat.update(DT, camera, still, legs);
      } finally {
        Math.random = original;
      }
    };
    return { cat, step };
  }

  for (const [mood, legs] of Object.entries(LEGS)) {
    // 第一种只在椅子底下晃,第二种会晃到外面来
    for (const [where, wide] of [["椅子底下", 0.2], ["椅子边缘", 0.5]] as const) {
      test(`红点在${where}晃两分钟(${mood}):不原地踏步、不来回甩头、不穿模`, () => {
        const { cat, step } = boot(20261224);
        const laser = new Vector3();
        const last = cat.position.clone();
        const headings: number[] = [];
        const trail: Point[] = [];
        let walking = 0;
        let still = 0;
        let stuck = 0;
        let inside = 0;
        for (let time = 0; time < 120; time += DT) {
          cat.chase(laser.set(CHAIR.x + Math.sin(time * 2.1) * wide, 0, CHAIR.z + 0.06 + Math.sin(time * 3.3) * wide));
          step(legs);
          const { heading } = cat["walker"];
          if (cat["act"] === "walk") {
            walking += 1;
            still = cat.position.distanceTo(last) < 2e-4 && Math.abs(heading - (headings[headings.length - 1] ?? heading)) < 1e-3 ? still + DT : 0;
            stuck = Math.max(stuck, still);
          }
          if (!isClear(cat.position.x, cat.position.z, legs, -1e-6)) inside += 1;
          headings.push(heading);
          trail.push({ x: cat.position.x, z: cat.position.z });
          last.copy(cat.position);
        }
        expect(walking).toBeGreaterThan(60);
        // 连续卡住最久多少秒;被夹在脚和椅子之间时允许偶尔改一次主意
        expect(stuck).toBeLessThan(0.25);
        expect(flips(headings, trail)).toBeLessThanOrEqual(2);
        expect(inside).toBe(0);
      });
    }
  }

  test("伏着时红点绕到身后:转身跟过去扑,不算白等", () => {
    const { cat, step } = boot(11);
    const dot = new Vector3();
    let pounced = false;
    cat.onPounce = () => (pounced = true);
    let behind = false;
    for (let time = 0; time < 12 && !pounced; time += DT) {
      behind ||= cat["act"] === "crouch";
      // 晃得够快它才有兴趣
      cat.chase(dot.set((behind ? -1.6 : -0.1) + Math.sin(time * 15) * 0.08, 0, behind ? -0.1 : 0));
      step(LEGS.coding);
      expect(cat["spurned"]).toBeNull();
    }
    expect(behind).toBe(true);
    expect(pounced).toBe(true);
    expect(Math.hypot(cat.position.x + 1.6, cat.position.z + 0.1)).toBeLessThan(0.45);
  });

  test("原地转身时落下纸团:照样去追", () => {
    const { cat, step } = boot(11);
    cat.visit(new Vector3(-1.6, 0.5, -0.2));
    for (let i = 0; i < 60 && cat["pivot"] === 0; i++) step(LEGS.coding);
    expect(cat["pivot"]).toBeGreaterThan(0);
    const ball = new Vector3(0.9, 0, 0.3);
    let pounced = false;
    cat.onPounce = () => (pounced = true);
    cat.fetch(ball);
    for (let time = 0; time < 8 && !pounced; time += DT) step(LEGS.coding);
    expect(pounced).toBe(true);
    expect(cat.position.distanceTo(ball)).toBeLessThan(0.45);
  });

  test("有人蹲到身后:起身踏步转过去再坐下;偏得不多就只转头", () => {
    for (const [bearing, moves] of [[-1.7, true], [1.25, false]] as const) {
      const { cat, step } = boot(11);
      const { x, z } = cat.position;
      const walker = cat["walker"];
      const before = walker.heading;
      cat.visit(new Vector3(x + Math.sin(bearing), 0.5, z + Math.cos(bearing)));
      let walked = false;
      for (let time = 0; time < 4; time += DT) {
        const act = cat["act"];
        const { heading } = walker;
        step(LEGS.coding);
        walked ||= cat["act"] === "walk";
        // 坐着时身子不许转:爪子没动
        if (act !== "walk" && cat["act"] !== "walk") expect(walker.heading).toBe(heading);
      }
      expect(walked).toBe(moves);
      expect(cat["act"]).toBe("sit");
      if (moves) expect(Math.abs(Math.sin((walker.heading - bearing) / 2))).toBeLessThan(Math.sin(0.3));
      else expect(walker.heading).toBe(before);
    }
  });

  test("暂停时动光标:身子、头、眼睛都不动;摸过之后不会一直打呼噜", () => {
    const { cat, step } = boot(11);
    const dot = new Vector3();
    for (let time = 0; time < 2; time += DT) step(LEGS.coding);
    step(LEGS.coding, true);
    const shot = () => {
      const numbers = [cat["nextGlance"], ...Object.values(cat["look"]), cat["face"].uniforms.uPupil.value, cat["face"].uniforms.uLid.value, ...cat["face"].uniforms.uLook.value.toArray()];
      cat.root.traverse((object) => numbers.push(...object.matrixWorld.elements));
      return numbers;
    };
    const before = shot();
    for (let i = 0; i < 300; i++) {
      cat.chase(dot.set(Math.sin(i * 0.1), 0, 0.3));
      step(LEGS.coding, true);
    }
    const after = shot();
    expect(Math.max(...after.map((value, i) => Math.abs(value - before[i])))).toBeLessThan(1e-9);

    for (let i = 0; i < 6; i++) {
      cat.pet();
      step(LEGS.coding, true);
    }
    expect(cat.doing).toBe("love");
    // 停手后舞台只再画两帧
    step(LEGS.coding, true);
    step(LEGS.coding, true);
    expect(cat.doing).not.toBe("love");
  });

  test("椅子转过来,脚伸到它身上:起身让开", () => {
    const { cat, step } = boot(7);
    const legs = LEGS.coding.map((leg) => leg.clone());
    cat.call(new Vector3(-0.2, 0, -0.6));
    for (let time = 0; time < 3; time += DT) step(legs);
    expect(Math.hypot(cat.position.x + 0.2, cat.position.z + 0.6)).toBeLessThan(0.1);
    expect(gap(cat.position, LEGS.phone)).toBeLessThan(CLEARANCE);
    for (let time = 0; time < 8; time += DT) {
      legs.forEach((leg, i) => leg.lerp(LEGS.phone[i], 1 - Math.exp(-DT * 2.2)));
      step(legs);
    }
    expect(gap(cat.position, LEGS.phone)).toBeGreaterThanOrEqual(CLEARANCE);
  });
});

describe("终端输入法", () => {
  const press = (key: string, keyCode: number, isComposing = false) => ({ key, keyCode, isComposing, metaKey: false, ctrlKey: false, altKey: false });
  function field() {
    const input = { value: "" };
    const typed = { text: "", composing: "", entered: 0 };
    const sink: TypingSink = {
      type(key) {
        if (key === "Enter") typed.entered += 1;
        else if (key === "Backspace") typed.text = typed.text.slice(0, -1);
        return true;
      },
      compose: (text) => void (typed.composing = text),
      insert(text) {
        typed.composing = "";
        typed.text += text;
      },
    };
    return { input, typed, sink };
  }

  test("英文键盘:每个字母只进一次,退格和回车照常", () => {
    const { input, typed, sink } = field();
    for (const key of "lss") {
      expect(pressKey(sink, press(key, key.toUpperCase().charCodeAt(0)))).toBe(false);
      input.value += key;
      inputText(sink, input, false);
    }
    expect(pressKey(sink, press("Backspace", 8))).toBe(true);
    expect(pressKey(sink, press("Enter", 13))).toBe(true);
    expect(typed).toEqual({ text: "ls", composing: "", entered: 1 });
  });

  test("Chrome 中文输入法:组字第一下 isComposing 为 false 也不重复;回车确认不提交", () => {
    const { input, typed, sink } = field();
    pressKey(sink, press("l", 229));
    input.value = "l";
    inputText(sink, input, true);
    pressKey(sink, press("s", 229, true));
    input.value = "ls";
    inputText(sink, input, true);
    expect(typed).toEqual({ text: "", composing: "ls", entered: 0 });
    pressKey(sink, press("Enter", 229, true));
    inputText(sink, input, true);
    commitText(sink, input);
    expect(typed).toEqual({ text: "ls", composing: "", entered: 0 });
    pressKey(sink, press("Enter", 13));
    expect(typed.entered).toBe(1);
  });

  test("Safari:先 input 后 compositionend,再补一个 229 回车", () => {
    const { input, typed, sink } = field();
    input.value = "猫";
    inputText(sink, input, false);
    commitText(sink, input);
    pressKey(sink, press("Enter", 229));
    expect(typed).toEqual({ text: "猫", composing: "", entered: 0 });
  });
});

describe("createSwr", () => {
  test("并发只回源一次,回源失败时返回旧值", async () => {
    let calls = 0;
    let broken = false;
    const read = createSwr(
      async () => {
        calls += 1;
        if (broken) throw new Error("upstream");
        return calls;
      },
      { freshMs: 60_000, staleMs: 60_000 },
    );
    expect(await Promise.all([read(), read()])).toEqual([{ data: 1, state: "MISS" }, { data: 1, state: "MISS" }]);
    expect(await read()).toEqual({ data: 1, state: "HIT" });
    broken = true;
    expect(await read(true)).toEqual({ data: 1, state: "STALE" });
  });

  test("没有旧值时把错误交给调用方", async () => {
    const read = createSwr(() => Promise.reject(new Error("upstream")), { freshMs: 1, staleMs: 1 });
    await expect(read()).rejects.toThrow("upstream");
  });
});
