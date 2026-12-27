/**
 * 猫怎么走路:在 0.1 m 网格上找路(A*),拉直成几段直线,再由 `Walker` 沿着走。
 * 只算平面上的数,不碰模型。家具永远不许进;他的脚会动,可能扫到猫身上,那时只许往外走。
 */
import { MathUtils, Vector3 } from "three";
import { STACKS } from "./papers";
import { CHAIR, HAUNTS, ROOM, isFree } from "./space";

export interface Point {
  readonly x: number;
  readonly z: number;
}

export const WALK = 0.5;
export const RUN = 1.35;
/** 猫的中心离家具、离他的脚至少多远 */
export const GIRTH = 0.2;
export const CLEARANCE = 0.27;
/** 找路时再多留一点:拐角处走偏几厘米、脚轻轻晃,都不必重新找路 */
const SLACK = 0.02;
const CELL = 0.1;
/** 沿线取样的间距;斜切直角时漏掉的深度是它的一半,须小于 SLACK */
const SAMPLE = 0.03;
/** 目标够不着时,每多走 1 米要换来至少近这么多米才值得:两边差不多近就待在这边,不来回换边 */
const DETOUR = 0.15;

/** 身体从中心向前、向后伸出多远 */
const HEAD = 0.27;
const TAIL = -0.14;
/** 头尾离家具的余量 */
const NOSE = 0.06;
/** 停下时身体离脚多远才算舒服;小于 CROWD 才起身让开,中间的差避免反复 */
const COMFORT = 0.24;
export const CROWD = 0.22;

const TURN = 3.2;
/** 偏离超过 70° 就原地转身 */
const PIVOT = Math.cos((70 * Math.PI) / 180);
const REPLAN = 0.25;
const SHIFT = 0.12;
/** 目标够不着时,它要挪出多远才改道 */
const COMMIT = 0.9;
/** 这么久没走出 PROGRESS 就是走不动了 */
const PATIENCE = 0.7;
const PROGRESS = 0.03;
const NOTHING: readonly Point[] = [];
/** 地上的纸摞:走过去踩着没事,但不在上面歇脚 */
const PILES = STACKS.filter(([, y]) => y < 0.1);
const PILE_CLEAR = 0.3;

export const wrapAngle = (angle: number): number => MathUtils.euclideanModulo(angle + Math.PI, Math.PI * 2) - Math.PI;

export function isClear(x: number, z: number, avoid: readonly Point[], slack: number): boolean {
  if (!isFree(x, z, GIRTH + slack)) return false;
  for (const other of avoid) if (Math.hypot(x - other.x, z - other.z) < CLEARANCE + slack) return false;
  return true;
}

/** 能否从 (px, pz) 迈到 (x, z)。已经贴着脚时允许离开,不许更近。 */
export function passable(px: number, pz: number, x: number, z: number, avoid: readonly Point[], slack: number): boolean {
  if (!isFree(x, z, GIRTH + slack)) return false;
  for (const other of avoid) {
    const then = Math.hypot(x - other.x, z - other.z);
    if (then < CLEARANCE + slack && then < Math.hypot(px - other.x, pz - other.z)) return false;
  }
  return true;
}

/** 沿直线能走到全程的几分之几;1 = 畅通。 */
export function runway(from: Point, to: Point, avoid: readonly Point[], slack: number): number {
  const dx = to.x - from.x;
  const dz = to.z - from.z;
  const length = Math.hypot(dx, dz);
  const count = Math.max(1, Math.ceil(length / SAMPLE));
  // 贴着家具转角起步时,角尖比采样间隔还窄:先看脚下这一小步,否则规划说能走、实际迈不出去
  const nudge = Math.min(1, 0.002 / Math.max(length, 1e-6));
  if (!passable(from.x, from.z, from.x + dx * nudge, from.z + dz * nudge, avoid, slack)) return 0;
  let px = from.x;
  let pz = from.z;
  for (let i = 1; i <= count; i++) {
    const x = from.x + (dx * i) / count;
    const z = from.z + (dz * i) / count;
    if (!passable(px, pz, x, z, avoid, slack)) return (i - 1) / count;
    px = x;
    pz = z;
  }
  return 1;
}

// ── 身体朝向 ──

/** 他的脚离猫身(头到尾根的线段)最近多远。 */
export function bodyGap(at: Point, heading: number, avoid: readonly Point[]): number {
  const fx = Math.sin(heading);
  const fz = Math.cos(heading);
  let gap = Infinity;
  for (const other of avoid) {
    const dx = other.x - at.x;
    const dz = other.z - at.z;
    const along = MathUtils.clamp(dx * fx + dz * fz, TAIL, HEAD);
    gap = Math.min(gap, Math.hypot(dx - fx * along, dz - fz * along));
  }
  return gap;
}

/** 朝这个方向待着,头和尾巴都不插进家具,也不碰他的脚。 */
export function fits(at: Point, heading: number, avoid: readonly Point[]): boolean {
  const fx = Math.sin(heading);
  const fz = Math.cos(heading);
  return isFree(at.x + fx * HEAD, at.z + fz * HEAD, NOSE) && isFree(at.x + fx * TAIL, at.z + fz * TAIL, NOSE) && bodyGap(at, heading, avoid) >= COMFORT;
}

/** 离 `want` 最近的放得下身体的朝向;略偏向当前朝向,左右一样好时不会摇摆。都放不下就返回 `want`。 */
export function clearHeading(at: Point, want: number, heading: number, avoid: readonly Point[]): number {
  let best = want;
  let least = Infinity;
  for (let i = 0; i <= 30; i++) {
    const offset = (i % 2 === 1 ? (i + 1) / 2 : -i / 2) * 0.2;
    const cost = Math.abs(offset) + 0.3 * Math.abs(wrapAngle(want + offset - heading));
    if (cost >= least || !fits(at, want + offset, avoid)) continue;
    best = want + offset;
    least = cost;
  }
  return best;
}

/** 让开他的脚时去哪里:近、不用绕家具、不压着纸摞,椅子转到哪边都碰不到的地方优先。 */
export function refuge(from: Point, avoid: readonly Point[]): Point | null {
  let best: Point | null = null;
  let least = Infinity;
  const consider = (x: number, z: number): void => {
    if (!isFree(x, z, 0.24)) return;
    for (const other of avoid) if (Math.hypot(x - other.x, z - other.z) < 0.55) return;
    for (const [px, , pz] of PILES) if (Math.hypot(x - px, z - pz) < PILE_CLEAR) return;
    const spot = { x, z };
    const cost = Math.hypot(x - from.x, z - from.z) + (runway(from, spot, NOTHING, 0) < 1 ? 0.8 : 0) + (Math.hypot(x - CHAIR.x, z - CHAIR.z) < 1.15 ? 0.5 : 0);
    if (cost >= least) return;
    best = spot;
    least = cost;
  };
  for (let ring = 2; ring <= 6; ring++) for (let i = 0; i < 16; i++) consider(from.x + Math.sin((i * Math.PI) / 8) * ring * 0.2, from.z + Math.cos((i * Math.PI) / 8) * ring * 0.2);
  for (const [x, z] of HAUNTS) consider(x, z);
  return best;
}

// ── 找路 ──

const COLS = Math.round((ROOM.x * 2) / CELL) + 1;
const ROWS = Math.round((ROOM.z * 2) / CELL) + 1;
const NODES = COLS * ROWS;
const NODE_X = Float64Array.from({ length: NODES }, (_, n) => (n % COLS) * CELL - ROOM.x);
const NODE_Z = Float64Array.from({ length: NODES }, (_, n) => Math.floor(n / COLS) * CELL - ROOM.z);
/** 家具不动,只算一次。最外圈必定不可走,找邻格时不用查越界 */
const WALLS = Uint8Array.from({ length: NODES }, (_, n) => (isFree(NODE_X[n], NODE_Z[n], GIRTH + SLACK) ? 0 : 1));
const STEP_X = [1, -1, 0, 0, 1, 1, -1, -1] as const;
const STEP_Z = [0, 0, 1, -1, 1, -1, 1, -1] as const;

const blocked = new Uint8Array(NODES);
const closed = new Uint8Array(NODES);
const travelled = new Float64Array(NODES);
const parent = new Int32Array(NODES);
const heapNode = new Int32Array(NODES * 8);
const heapKey = new Float64Array(NODES * 8);
let heapSize = 0;

function push(node: number, key: number): void {
  let i = heapSize++;
  while (i > 0) {
    const up = (i - 1) >> 1;
    if (heapKey[up] <= key) break;
    heapKey[i] = heapKey[up];
    heapNode[i] = heapNode[up];
    i = up;
  }
  heapKey[i] = key;
  heapNode[i] = node;
}

function pop(): number {
  const top = heapNode[0];
  heapSize -= 1;
  const key = heapKey[heapSize];
  const node = heapNode[heapSize];
  let i = 0;
  for (;;) {
    let child = i * 2 + 1;
    if (child >= heapSize) break;
    if (child + 1 < heapSize && heapKey[child + 1] < heapKey[child]) child += 1;
    if (heapKey[child] >= key) break;
    heapKey[i] = heapKey[child];
    heapNode[i] = heapNode[child];
    i = child;
  }
  heapKey[i] = key;
  heapNode[i] = node;
  return top;
}

export interface Route {
  /** 依次走过的拐点,不含起点;空 = 无处可去 */
  readonly points: readonly Point[];
  /** 终点就是目标本身;否则是能走到的、离目标最近的地方 */
  readonly exact: boolean;
  /** 起点太挤,第一段只为走到空地。`forced`:被两只脚夹住,往哪走都会先靠近其中一只 */
  readonly exit: "none" | "soft" | "forced";
}

export function plan(from: Point, to: Point, avoid: readonly Point[]): Route {
  blocked.set(WALLS);
  const wide = CLEARANCE + SLACK;
  for (const other of avoid) {
    const left = Math.max(0, Math.ceil((other.x + ROOM.x - wide) / CELL));
    const right = Math.min(COLS - 1, Math.floor((other.x + ROOM.x + wide) / CELL));
    const near = Math.min(ROWS - 1, Math.floor((other.z + ROOM.z + wide) / CELL));
    for (let row = Math.max(0, Math.ceil((other.z + ROOM.z - wide) / CELL)); row <= near; row++) {
      for (let n = row * COLS + left; n <= row * COLS + right; n++) if (Math.hypot(NODE_X[n] - other.x, NODE_Z[n] - other.z) < wide) blocked[n] = 1;
    }
  }

  // 起点:最近的、能直接走过去的空格;被脚夹住时退而求其次,只要求不穿家具
  let start = -1;
  let exit: Route["exit"] = isClear(from.x, from.z, avoid, SLACK) ? "none" : "soft";
  let closest = 0.9;
  for (let n = 0; n < NODES; n++) {
    if (blocked[n] === 1) continue;
    const distance = Math.hypot(NODE_X[n] - from.x, NODE_Z[n] - from.z);
    if (distance >= closest || runway(from, { x: NODE_X[n], z: NODE_Z[n] }, avoid, 0) < 1) continue;
    start = n;
    closest = distance;
  }
  if (start < 0) {
    exit = "forced";
    closest = Infinity;
    for (let n = 0; n < NODES; n++) {
      if (blocked[n] === 1) continue;
      const distance = Math.hypot(NODE_X[n] - from.x, NODE_Z[n] - from.z);
      if (distance >= closest || runway(from, { x: NODE_X[n], z: NODE_Z[n] }, NOTHING, 0) < 1) continue;
      start = n;
      closest = distance;
    }
  }
  if (start < 0) return { points: [], exact: false, exit: "none" };

  closed.fill(0);
  travelled.fill(Infinity);
  heapSize = 0;
  const reachable = isClear(to.x, to.z, avoid, SLACK);
  let exact = false;
  let end = start;
  let least = Infinity;
  // 附近几格都算起点,由全程长短决定从哪格出去:只取最近的一格,常常先退一步再掉头
  const near = exit === "forced" ? NOTHING : avoid;
  for (let n = 0; n < NODES; n++) {
    if (blocked[n] === 1) continue;
    const distance = Math.hypot(NODE_X[n] - from.x, NODE_Z[n] - from.z);
    if (n !== start && (distance > closest + 0.15 || runway(from, { x: NODE_X[n], z: NODE_Z[n] }, near, 0) < 1)) continue;
    travelled[n] = distance;
    parent[n] = -1;
    push(n, distance + Math.hypot(NODE_X[n] - to.x, NODE_Z[n] - to.z));
  }
  while (heapSize > 0) {
    const node = pop();
    if (closed[node] === 1) continue;
    closed[node] = 1;
    const rest = Math.hypot(NODE_X[node] - to.x, NODE_Z[node] - to.z);
    if (reachable && rest <= CELL && runway({ x: NODE_X[node], z: NODE_Z[node] }, to, avoid, SLACK) === 1) {
      exact = true;
      end = node;
      break;
    }
    const score = rest + DETOUR * travelled[node];
    if (score < least) {
      least = score;
      end = node;
    }
    for (let i = 0; i < 8; i++) {
      const next = node + STEP_X[i] + STEP_Z[i] * COLS;
      if (blocked[next] === 1 || closed[next] === 1) continue;
      // 斜走时两侧都得空着,不切角
      if (i > 3 && (blocked[node + STEP_X[i]] === 1 || blocked[node + STEP_Z[i] * COLS] === 1)) continue;
      const cost = travelled[node] + (i > 3 ? Math.SQRT2 : 1) * CELL;
      if (cost >= travelled[next]) continue;
      travelled[next] = cost;
      parent[next] = node;
      push(next, cost + Math.hypot(NODE_X[next] - to.x, NODE_Z[next] - to.z));
    }
  }

  const trail: Point[] = [];
  for (let node = end; node >= 0; node = parent[node]) trail.push({ x: NODE_X[node], z: NODE_Z[node] });
  trail.reverse();
  if (exact) trail.push({ x: to.x, z: to.z });

  // 拉直:从每个拐点尽量看远
  const points: Point[] = [];
  let anchor = from;
  let i = 0;
  if (exit !== "none") {
    anchor = trail[0];
    points.push(anchor);
    i = 1;
  }
  while (i < trail.length) {
    while (i + 1 < trail.length && runway(anchor, trail[i + 1], avoid, SLACK) === 1) i++;
    anchor = trail[i];
    points.push(anchor);
    i++;
  }
  return { points, exact, exit };
}

// ── 走 ──

export type Progress = "moving" | "arrived" | "stuck";

/** 沿路线走的身体:位置、朝向、速度。永远不会踏进走不过去的地方。 */
export class Walker {
  readonly at = new Vector3();
  heading: number;
  /** 目标在动时直接改它,路线由 `follow` 按需重找 */
  readonly goal = new Vector3();
  private readonly planned = new Vector3();
  private route: Route = { points: [], exact: true, exit: "none" };
  private leg = 0;
  /** 离上次找路多久;这条路是否已知走不通 */
  private age = 0;
  private stale = false;
  private drive = 0;
  private hurry = 0;
  private spin = 0;
  /** 走没走动:上次确认有进展的位置与之后的时间 */
  private readonly mark = new Vector3();
  private stall = 0;

  constructor(x: number, z: number, heading: number) {
    this.at.set(x, 0, z);
    this.goal.copy(this.at);
    this.planned.copy(this.at);
    this.heading = heading;
  }

  get exact(): boolean {
    return this.route.exact;
  }

  head(x: number, z: number, avoid: readonly Point[]): void {
    this.goal.set(x, 0, z);
    this.mark.copy(this.at);
    this.stall = 0;
    this.replan(avoid);
  }

  /** 走到了才发现目标已经挪开:改道过去(仍守重找的间隔)。返回 false = 这条路就是冲着这里来的,没法更近了。 */
  reroute(x: number, z: number, avoid: readonly Point[]): boolean {
    if (Math.hypot(x - this.planned.x, z - this.planned.z) <= SHIFT) return false;
    if (this.age >= REPLAN) this.head(x, z, avoid);
    else this.goal.set(x, 0, z);
    return true;
  }

  /** 就停在这儿;余速由 `follow` / `coast` 滑完。 */
  stop(): void {
    this.goal.copy(this.at);
    this.planned.copy(this.at);
    this.route = { points: [], exact: true, exit: "none" };
    this.leg = 0;
    this.stale = false;
    this.stall = 0;
  }

  private replan(avoid: readonly Point[]): void {
    this.route = plan(this.at, this.goal, avoid);
    this.planned.copy(this.goal);
    this.leg = 0;
    this.age = 0;
    this.stale = false;
  }

  /** 目标挪到值得改道的地方了。够不着的目标在家具底下乱晃时,最近的边缘会左右换边:认准一处走到底,不来回甩头。 */
  private strayed(avoid: readonly Point[]): boolean {
    const { goal, planned } = this;
    const moved = Math.hypot(goal.x - planned.x, goal.z - planned.z);
    if (this.route.exact) return moved > SHIFT;
    return moved > COMMIT || (this.age > 1 && moved > SHIFT && isClear(goal.x, goal.z, avoid, SLACK));
  }

  /** 剩下的路是否还畅通。 */
  private open(avoid: readonly Point[]): boolean {
    const { points, exit } = this.route;
    let from: Point = this.at;
    for (let i = this.leg; i < points.length; i++) {
      if (!(i === 0 && exit === "forced") && runway(from, points[i], avoid, 0) < 1) return false;
      from = points[i];
    }
    return true;
  }

  private step(dx: number, dz: number, avoid: readonly Point[]): boolean {
    const { at } = this;
    if (!passable(at.x, at.z, at.x + dx, at.z + dz, avoid, 0)) return false;
    at.set(at.x + dx, 0, at.z + dz);
    return true;
  }

  /** 转向 `want`,返回转之前还差多少。身子有惯性:改主意时先慢下来再往回转,不会一帧反向。 */
  turn(want: number, dt: number, rate: number): number {
    const left = wrapAngle(want - this.heading);
    this.spin += (MathUtils.clamp(left * 4, -rate, rate) - this.spin) * (1 - Math.exp(-dt * 14));
    this.heading += this.spin * dt;
    return left;
  }

  /** 不再使劲,顺着惯性停下。 */
  coast(dt: number, avoid: readonly Point[]): void {
    this.hurry *= Math.exp(-dt * 6);
    this.spin *= Math.exp(-dt * 6);
    this.drive = this.drive < 0.01 ? 0 : this.drive * Math.exp(-dt * 9);
    if (this.drive > 0 && !this.step(Math.sin(this.heading) * this.drive * dt, Math.cos(this.heading) * this.drive * dt, avoid)) this.drive = 0;
  }

  /** 走一帧。`run`:0 走、1 跑;`reach`:离终点多近就算到。 */
  follow(dt: number, avoid: readonly Point[], run: number, reach: number): Progress {
    const { at } = this;
    this.age += dt;
    if (this.age >= REPLAN && (this.stale || this.strayed(avoid) || !this.open(avoid))) this.replan(avoid);

    const { points, exit } = this.route;
    // 看得见下一个拐点就直接朝它去,转角自然变圆;要留余量,否则会贴着边界寸步难行
    while (this.leg < points.length - 1) {
      const here = points[this.leg];
      const near = Math.hypot(here.x - at.x, here.z - at.z);
      if (near > 0.005 && runway(at, points[this.leg + 1], avoid, near > 0.04 ? SLACK / 2 : 0) < 1) break;
      this.leg++;
    }
    const last = this.leg >= points.length - 1;
    const target: Point = points.length > 0 ? points[this.leg] : at;
    const dx = target.x - at.x;
    const dz = target.z - at.z;
    const distance = Math.hypot(dx, dz);
    if (last && distance <= reach) {
      this.coast(dt, avoid);
      return "arrived";
    }

    this.hurry += (run - this.hurry) * (1 - Math.exp(-dt * 6));
    const left = this.turn(Math.atan2(dx, dz), dt, TURN + this.hurry * 2.5);
    const facing = Math.max(0, (Math.cos(left) - PIVOT) / (1 - PIVOT));
    let want = MathUtils.lerp(WALK, RUN, this.hurry) * facing;
    if (last) want = Math.min(want, 0.08 + 3 * (distance - reach));
    // 刹车比起步快,急转时不会冲出去
    this.drive += (want - this.drive) * (1 - Math.exp(-dt * (want < this.drive ? 14 : 6)));
    const pace = Math.min(this.drive * dt, distance);
    const around = this.leg === 0 && exit === "forced" ? NOTHING : avoid;
    if (!this.step(Math.sin(this.heading) * pace, Math.cos(this.heading) * pace, around)) {
      // 弧线会蹭到东西:改沿已确认畅通的直线走;还没转过身就先只转身
      if (facing === 0) this.drive = 0;
      else if (!this.step((dx / distance) * pace, (dz / distance) * pace, around)) {
        this.drive = 0;
        this.stale = true;
      }
    }

    if (Math.hypot(at.x - this.mark.x, at.z - this.mark.z) > PROGRESS) {
      this.mark.copy(at);
      this.stall = 0;
    } else if (facing > 0) this.stall += dt;
    return this.stall > PATIENCE ? "stuck" : "moving";
  }
}
