import { describe, expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { CHASE, CatMind, REST, type Point } from "../src/components/home/companion/cat-mind";
import { CatPose, parseCat } from "../src/components/home/companion/cat-pose";
import { CITY_PARTICLES, SCENERY_FLOATS, createScenery, type Day } from "../src/components/home/companion/scenery";

const SCALE = 148;

function cat(at: Point): CatMind {
  const mind = new CatMind(SCALE);
  mind.settle(at, SCALE);
  return mind;
}

function run(mind: CatMind, seconds: number, target: Point | null): void {
  for (let i = 0; i < seconds * 60; i++) mind.update(1 / 60, target, target);
}

describe("cat mind", () => {
  test("from any direction it reaches the pointer, sits beside it and stays put", () => {
    for (let i = 0; i < 16; i++) {
      const angle = (i / 16) * Math.PI * 2;
      const mind = cat({ x: 800, y: 500 });
      const target = { x: 800 + Math.cos(angle) * 600, y: 500 + Math.sin(angle) * 420 };
      run(mind, 4, target);
      expect(mind.settled).toBe(true);
      const distance = Math.hypot(target.x - mind.x, target.y - mind.y);
      expect(distance).toBeLessThan(REST + 6);
      expect(distance).toBeGreaterThan(REST * 0.5);
      const { x, y } = mind;
      run(mind, 1, target);
      expect([mind.x, mind.y]).toEqual([x, y]);
    }
  });

  test("the pointer can come over and touch a sitting cat without scaring it off", () => {
    const mind = cat({ x: 400, y: 400 });
    const { x, y } = mind;
    for (let offset = CHASE - 10; offset >= 0; offset -= 5) run(mind, 0.05, { x: 400 + offset, y: 400 });
    expect([mind.x, mind.y]).toEqual([x, y]);
  });

  test("it falls asleep when nothing happens, and wakes when the pointer goes far", () => {
    const mind = cat({ x: 400, y: 400 });
    run(mind, 25, { x: 460, y: 400 });
    expect(mind.still).toBe(true);
    run(mind, 5, { x: 1200, y: 400 });
    expect(mind.asleep).toBe(false);
    expect(1200 - mind.x).toBeLessThan(REST + 6);
  });
});

describe("cat.bin", () => {
  test("matches the layout and stands on the ground in every clip", async () => {
    const file = await readFile(new URL("../src/components/home/companion/cat.bin", import.meta.url));
    const data = parseCat(new Uint8Array(file).buffer);
    const pose = new CatPose(data);
    const none = { walk: 0, run: 0, sit: 0, curl: 0, crouch: 0, leap: 0, stretch: 0 };
    for (const name of Object.keys(none) as (keyof typeof none)[]) {
      pose.blend({ ...none, [name]: 1 }, { ...none, [name]: 0.37 });
      const [, height] = pose.pivot;
      expect(height).toBeGreaterThan(0.05);
      expect(height).toBeLessThan(0.8);
    }
  });
});

describe("commit city", () => {
  /** 各楼在第几排第几列、多高(由屋顶粒子还原) */
  function roofs(days: readonly Day[]): Map<string, number> {
    const data = createScenery(days);
    const found = new Map<string, number>();
    for (let i = 0; i < CITY_PARTICLES; i++) {
      const [x, y, z, , up] = data.subarray(i * SCENERY_FLOATS, i * SCENERY_FLOATS + 5);
      if (up === 1 && y > 0.03) found.set(`${Math.round(z / 0.29) + 2}:${Math.round(x / 0.29) + 3}`, y);
    }
    return found;
  }

  test("puts each day on its weekday, newest week in front, taller for more commits", () => {
    // 2026-12-20 是周日,2026-12-19 是周六
    const city = roofs([
      { date: "2026-12-18", commits: 0 },
      { date: "2026-12-19", commits: 4 },
      { date: "2026-12-20", commits: 16 },
    ]);
    expect([...city.keys()].sort()).toEqual(["3:6", "4:0"]);
    expect(city.get("4:0") ?? 0).toBeGreaterThan(city.get("3:6") ?? 0);
  });

  test("shows only empty plots without data, and drops days older than the grid", () => {
    expect(roofs([]).size).toBe(0);
    const days = Array.from({ length: 60 }, (_, i) => ({ date: new Date(Date.UTC(2026, 9, 1 + i)).toISOString().slice(0, 10), commits: 1 }));
    expect(roofs(days).size).toBeLessThanOrEqual(35);
  });
});
