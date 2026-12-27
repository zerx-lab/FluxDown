/**
 * 每个未关闭的 issue 是一张打印出来的纸:一部分散在地上和桌上,其余一摞摞堆着。
 *
 * - 静止位置只由编号决定;弹簧驱动位移,所以能被带起的风掀动、拿起来读、揉成团扔出去。
 * - 揉成团是同一张网格的顶点变形,不换模型。
 * - 扔进纸篓会自己展开弹回来:issue 没关,扔不掉。真正关闭的才会揉成团飞进篓里。
 */
import {
  BufferAttribute,
  InstancedBufferAttribute,
  InstancedMesh,
  MathUtils,
  Matrix4,
  MeshStandardMaterial,
  PlaneGeometry,
  Quaternion,
  Ray,
  Sphere,
  Vector3,
} from "three";
import type { RoomFrame, RoomIssue } from "@/lib/room";
import { ATLAS, PageAtlas, ReadingPage, type PageCopy } from "./paper-art";
import { lit, type Shared } from "./shading";
import { BASKET, CHAIR, DESK, ROOM, SHELF_Z, SHELVES, groundAt, hash, isFree } from "./space";

export type Arrangement = "scatter" | "stack" | "storm";
/** 扔出去的后果:被纸篓弹回 / 砸到开发者 / 砸到猫 */
export type ThrowResult = "reject" | "hit" | "cat";

const CAPACITY = 420;
const CELLS = ATLAS.cols * ATLAS.rows;
/** 比 A4 略大一点,远处才认得出是纸 */
const SHEET = { w: 0.215, h: 0.304 } as const;
/** 一摞里相邻两张的间距(米) */
const PLY = 0.0017;
/** 散放的比例;其余堆成摞 */
const LOOSE = 0.24;
const STIFFNESS = 42;
const DAMPING = 9.5;
const GRAVITY = 9.8;
const MAX_THROW = 8;
/** 瞄准的宽容度(米):指到身边一点也算 */
const AIM_SLACK = 0.14;
/** 甩动时顺着手势往前看多久(秒):没拖到人身上就松手也算瞄着他 */
const AIM_AHEAD = 0.3;
/** 飞行按固定小步推进:掉帧时不会穿过人,落点也不偏 */
const FLIGHT_STEP = 1 / 120;
const FIELD_RADIUS = 0.42;
/** 揉成团后的半径 */
const BALL = 0.047;
/** 风暴里的纸与转椅中心、与镜头至少隔开的水平距离(米) */
const CLEAR = { chair: 0.45, eye: 0.5 } as const;

const [SHELF_TOP, SHELF_X0, SHELF_X1] = SHELVES[SHELVES.length - 1];
/** 纸能落住的家具台面:[x0, x1, z0, z1, 台面高] */
const SURFACES: readonly (readonly [number, number, number, number, number])[] = [
  [DESK.x - DESK.w / 2, DESK.x + DESK.w / 2, DESK.z - DESK.d / 2, DESK.z + DESK.d / 2, DESK.y],
  [-0.95, 1.65, 1.66, 2.3, 0.68], // 矮柜
  [-2.6, -1.0, 0.5, 2.3, 0.45], // 单椅坐面
  [SHELF_X0, SHELF_X1, -ROOM.z, 2 * SHELF_Z + ROOM.z, SHELF_TOP], // 架子顶层,背板贴着后墙
];

/** 摞的位置:[x, y, z, 朝向] */
export const STACKS: readonly (readonly [number, number, number, number])[] = [
  [0.82, 0.002, -1.3, 0.12],
  [1.16, 0.002, -1.42, -0.2],
  [0.2, 0.002, -0.76, 0.5],
  [-2.2, 0.002, -0.42, 1.4],
  [1.95, 0.002, -1.36, 0.3],
  [-0.02, DESK.y, -1.68, -0.1],
  [1.2, 0.684, 2.02, 0.2],
  [2.05, 0.002, 0.62, -0.5],
];

/** 他的脚踝和脚尖落在地上的位置 [x, z]:前四个是打电话,后四个是写代码。纸铺在这里会被鞋穿过 */
const FEET: readonly (readonly [number, number])[] = [
  [-0.34, -0.86],
  [-0.22, -0.8],
  [-0.76, -0.84],
  [-0.69, -0.72],
  [-0.94, -1.55],
  [-0.68, -1.5],
  [-0.96, -1.69],
  [-0.66, -1.64],
];
/** 离脚多远(米):散放时留足余量;扔过去的只要不压在鞋下 */
const FOOT_CLEAR = { scatter: 0.26, thrown: 0.2 } as const;
/** 扔出去的纸离地上的纸摞多远(米):再近就埋进摞里看不见了 */
const STACK_CLEAR = 0.24;

const Y_AXIS = new Vector3(0, 1, 0);
const matrix = new Matrix4();
const scale = new Vector3();
const target = new Vector3();
const facing = new Quaternion();
const spin = new Quaternion();
const lean = new Vector3();
const sight = new Ray();
const HIDDEN = new Matrix4().makeScale(0, 0, 0);

interface Paper {
  readonly issue: RoomIssue;
  readonly slot: number;
  readonly loose: boolean;
  /** 归属的摞与在摞里的序号 */
  readonly stack: number;
  ply: number;
  readonly home: Vector3;
  /** 被扔出或放到别处,留在 `home`,直到下次变阵 */
  stray: boolean;
  /** 正跟着风暴转 */
  storming: boolean;
  readonly turnHome: number;
  readonly at: Vector3;
  readonly velocity: Vector3;
  readonly turn: Quaternion;
  mode: "spring" | "held" | "free" | "leaving";
  /** 变阵时还要等多久才动身(秒) */
  wait: number;
  /** 还要在纸篓里躺多久(秒) */
  binned: number;
  leaving: number;
  crumple: number;
  crumpleTo: number;
  rank: number;
  grow: number;
}

/** 碰撞用的球:人的头和躯干、猫 */
export interface Obstacle {
  at: Vector3;
  r: number;
  result: ThrowResult;
}

/** 瞄准纸篓时的落点:略低于篓口 */
const RIM: Obstacle = { at: new Vector3(BASKET.x, BASKET.h - 0.02, BASKET.z), r: 0.1, result: "reject" };

/** 散落点:围着椅子和桌子前方,越远越稀。 */
export function scatter(n: number): { x: number; z: number } {
  for (let i = 0; i < 40; i++) {
    const angle = hash(n, 20 + i) * Math.PI * 2;
    const radius = 0.35 + hash(n, 80 + i) ** 0.7 * 1.9;
    const x = 0.25 + Math.cos(angle) * radius * 1.1;
    const z = -0.42 + Math.sin(angle) * radius * 0.85;
    if (
      isFree(x, z, 0.13) &&
      FEET.every(([fx, fz]) => Math.hypot(x - fx, z - fz) >= FOOT_CLEAR.scatter) &&
      STACKS.every(([sx, sy, sz]) => sy > 0.1 || Math.hypot(x - sx, z - sz) > 0.3)
    )
      return { x, z };
  }
  return { x: 0.9 + hash(n, 5) * 0.5, z: 0.2 + hash(n, 6) * 0.8 };
}

/** 散放时的原位,由编号决定。 */
function nest(n: number, out: Vector3): Vector3 {
  const { x, z } = scatter(n);
  return out.set(x, groundAt(x, z) + 0.003 + hash(n, 7) * 0.012, z);
}

/** 离 (x, z) 最近、能摊开一张纸的空地:一圈圈往外找。 */
function clearing(n: number, x: number, z: number, out: Vector3): void {
  for (let ring = 0; ring < 80; ring++) {
    for (let i = 0; i < (ring === 0 ? 1 : 24); i++) {
      const angle = (i / 24) * Math.PI * 2;
      const px = x + Math.cos(angle) * ring * 0.03;
      const pz = z + Math.sin(angle) * ring * 0.03;
      if (!isFree(px, pz, 0.1)) continue;
      if (FEET.some(([fx, fz]) => Math.hypot(px - fx, pz - fz) < FOOT_CLEAR.thrown)) continue;
      if (STACKS.some(([sx, sy, sz]) => sy < 0.1 && Math.hypot(px - sx, pz - sz) < STACK_CLEAR)) continue;
      out.set(px, groundAt(px, pz) + 0.004 + hash(n, 7) * 0.012, pz);
      return;
    }
  }
}

/** 从高度 `y` 往下落会先碰到的家具台面;下面只有地面时为 null。 */
function surfaceUnder(x: number, z: number, y: number): number | null {
  let best: number | null = null;
  for (const [x0, x1, z0, z1, top] of SURFACES) {
    if (x > x0 && x < x1 && z > z0 && z < z1 && y >= top - 0.01 && (best === null || top > best)) best = top;
  }
  return best;
}

/** 水平推到圆外;返回是否推动了。 */
function pushOut(p: Vector3, x: number, z: number, radius: number): boolean {
  const dx = p.x - x;
  const dz = p.z - z;
  const distance = Math.hypot(dx, dz);
  if (distance >= radius) return false;
  if (distance < 1e-4) p.x = x + radius;
  else {
    p.x = x + (dx / distance) * radius;
    p.z = z + (dz / distance) * radius;
  }
  return true;
}

/** 让开转椅和镜头。两个圆相交时轮流推会来回弹,改停在同侧的交点上,位置随输入连续变化。 */
function keepClear(p: Vector3, eye: Vector3): void {
  pushOut(p, eye.x, eye.z, CLEAR.eye);
  if (!pushOut(p, CHAIR.x, CHAIR.z, CLEAR.chair)) return;
  if (Math.hypot(p.x - eye.x, p.z - eye.z) >= CLEAR.eye - 1e-6) return;
  const ex = eye.x - CHAIR.x;
  const ez = eye.z - CHAIR.z;
  const apart = Math.hypot(ex, ez);
  const along = (apart ** 2 + CLEAR.chair ** 2 - CLEAR.eye ** 2) / (2 * apart);
  const side = ex * (p.z - CHAIR.z) - ez * (p.x - CHAIR.x) < 0 ? -1 : 1;
  const across = side * Math.sqrt(Math.max(0, CLEAR.chair ** 2 - along ** 2));
  p.x = CHAIR.x + (ex * along - ez * across) / apart;
  p.z = CHAIR.z + (ez * along + ex * across) / apart;
}

const VERTEX_PARS = /* glsl */ `
  attribute vec4 aSheet;
  varying vec3 vSheet;
  varying vec2 vPage;
  float bump(vec3 p) { return sin(p.x * 3.1 + aSheet.z) * sin(p.y * 4.3 + aSheet.z * 2.0) * sin(p.z * 3.7 + aSheet.z * 3.0); }
`;
/** aSheet = [图集格子(-1 = 高清页), 揉皱 0..1, 随机种子, 高亮] */
const VERTEX_BODY = /* glsl */ `
  vPage = uv;
  vSheet = vec3(aSheet.x, aSheet.y, aSheet.w);
  vec2 q = uv - 0.5;
  float wild = aSheet.z;
  transformed.y += 0.007 * (sin(q.x * 3.0 + wild) * q.y + q.x * q.x * (0.8 + sin(wild * 1.7)) * 1.6);
  if (aSheet.y > 0.001) {
    float lon = q.x * 6.2831;
    float lat = q.y * 3.1416;
    vec3 ball = vec3(cos(lat) * sin(lon), sin(lat), cos(lat) * cos(lon));
    float crease = 1.0 + 0.26 * bump(ball * 2.2) + 0.12 * bump(ball * 5.3 + 1.7);
    transformed = mix(transformed, ball * ${BALL} * crease, smoothstep(0.0, 1.0, aSheet.y));
  }
`;

export class Papers {
  readonly mesh: InstancedMesh;
  readonly items = new Map<number, Paper>();
  private readonly atlas = new PageAtlas();
  private readonly page = new ReadingPage();
  private readonly sheet: InstancedBufferAttribute;
  private readonly free = Array.from({ length: CAPACITY }, (_, i) => CAPACITY - 1 - i);
  private readonly material: MeshStandardMaterial;
  private arrangement: Arrangement = "scatter";
  private held: Paper | null = null;
  private reading: { n: number; at: Vector3; turn: Quaternion } | null = null;
  private readonly hand = new Vector3();
  private readonly handVelocity = new Vector3();
  private readonly handTurn = new Quaternion();
  private settled = false;
  /** 扔出或放下的纸落在地上停住时触发一次:`at` 是它最终留下的位置,`ball` 为揉成团的 */
  onFloor: ((at: Vector3, ball: boolean) => void) | null = null;

  constructor(
    shared: Shared,
    private readonly repo: string,
    private readonly copy: PageCopy,
    private readonly onThrow: (result: ThrowResult) => void,
  ) {
    const geometry = new PlaneGeometry(SHEET.w, SHEET.h, 8, 10).rotateX(-Math.PI / 2);
    // 贴图不翻转:页眉在 -z 一侧
    const uv = geometry.getAttribute("uv") as BufferAttribute;
    for (let i = 0; i < uv.count; i++) uv.setY(i, 1 - uv.getY(i));
    this.sheet = new InstancedBufferAttribute(new Float32Array(CAPACITY * 4), 4);
    geometry.setAttribute("aSheet", this.sheet);
    this.material = lit(new MeshStandardMaterial({ roughness: 0.92, flatShading: true, side: 2 }), shared, {
      key: "paper",
      shade: [0.66, 0.7, 1], rim: 0,
      uniforms: { uAtlas: { value: this.atlas.texture }, uPage: { value: this.page.texture } },
      vertexPars: VERTEX_PARS,
      vertexBody: VERTEX_BODY,
      fragmentPars: "uniform sampler2D uAtlas, uPage; varying vec3 vSheet; varying vec2 vPage;",
      color: /* glsl */ `
        vec2 cell = vec2(mod(vSheet.x + 0.5, ${ATLAS.cols}.0) - 0.5, floor((vSheet.x + 0.5) / ${ATLAS.cols}.0));
        vec2 onAtlas = (floor(cell + 0.5) + clamp(vPage, 0.02, 0.98)) / vec2(${ATLAS.cols}.0, ${ATLAS.rows}.0);
        vec3 print = vSheet.x < -0.5 ? texture2D(uPage, vPage).rgb : textureGrad(uAtlas, onAtlas, dFdx(vPage) / vec2(${ATLAS.cols}.0, ${ATLAS.rows}.0), dFdy(vPage) / vec2(${ATLAS.cols}.0, ${ATLAS.rows}.0)).rgb;
        diffuseColor.rgb = gl_FrontFacing ? print : vec3(0.66, 0.64, 0.58);`,
      // 被指到的那张纸略微透亮;读的时候保证看得清
      emissive: "totalEmissiveRadiance += diffuseColor.rgb * (vSheet.z * 0.16 + (vSheet.x < -0.5 ? 0.46 : 0.0));",
    });
    this.mesh = new InstancedMesh(geometry, this.material, CAPACITY);
    this.mesh.castShadow = this.mesh.receiveShadow = true;
    this.mesh.frustumCulled = false;
    for (let i = 0; i < CAPACITY; i++) this.mesh.setMatrixAt(i, HIDDEN);
  }

  apply(frame: RoomFrame, instant: boolean): void {
    const open = new Set<number>();
    for (const issue of frame.issues) {
      open.add(issue.n);
      const existing = this.items.get(issue.n);
      if (!existing) this.add(issue, instant);
      else if (existing.mode === "leaving") Object.assign(existing, { mode: "spring", leaving: 0, crumpleTo: 0 });
    }
    for (const item of this.items.values()) {
      if (open.has(item.issue.n) || item.mode === "leaving") continue;
      if (item === this.held) this.held = null;
      if (instant) this.remove(item);
      else Object.assign(item, { mode: "leaving", crumpleTo: 1 });
    }
    this.sort();
  }

  private add(issue: RoomIssue, instant: boolean): void {
    const slot = this.free.pop();
    if (slot === undefined) return;
    const { n } = issue;
    const loose = hash(n, 9) < LOOSE;
    const stack = Math.floor(hash(n, 10) * STACKS.length);
    const home = nest(n, new Vector3());
    const turnHome = loose ? hash(n, 2) * Math.PI * 2 : STACKS[stack][3] + (hash(n, 3) - 0.5) * 0.3;
    const item: Paper = {
      issue,
      slot,
      loose,
      stack,
      ply: 0,
      home,
      stray: false,
      storming: false,
      turnHome,
      at: home.clone(),
      velocity: new Vector3(),
      turn: new Quaternion().setFromAxisAngle(Y_AXIS, turnHome),
      mode: "spring",
      wait: 0,
      binned: 0,
      leaving: 0,
      crumple: 0,
      crumpleTo: 0,
      rank: 0,
      grow: 1,
    };
    if (!instant) item.at.set(home.x * 0.6, 2.3, home.z * 0.6);
    this.items.set(n, item);
    this.atlas.draw(slot % CELLS, issue);
  }

  private remove(item: Paper): void {
    this.mesh.setMatrixAt(item.slot, HIDDEN);
    this.free.push(item.slot);
    this.items.delete(item.issue.n);
  }

  /** 新的在上:重排每一摞的次序与变阵的先后。 */
  private sort(): void {
    const height = new Array<number>(STACKS.length).fill(0);
    const sorted = [...this.items.values()].sort((a, b) => a.issue.n - b.issue.n);
    sorted.forEach((item, i) => {
      item.rank = sorted.length - 1 - i;
      if (!item.stray && (this.arrangement === "stack" || !item.loose)) item.ply = height[item.stack]++;
    });
    this.settled = false;
  }

  arrange(arrangement: Arrangement): void {
    this.arrangement = arrangement;
    for (const item of this.items.values()) {
      if (item.stray) nest(item.issue.n, item.home);
      item.stray = false;
    }
    this.sort();
    for (const item of this.items.values()) {
      item.wait = item === this.held ? 0 : item.rank * 0.003;
      item.binned = 0;
      item.crumpleTo = 0;
      if (item.mode === "free") item.mode = "spring";
    }
  }

  // ── 拿起、扔出、读 ──

  /** 射线碰到的最近一张纸。 */
  pick(ray: Ray): { n: number; distance: number } | null {
    let best: { n: number; distance: number } | null = null;
    const sphere = new Sphere();
    const hit = new Vector3();
    for (const { at, issue, mode, loose, stray } of this.items.values()) {
      if (mode === "leaving") continue;
      sphere.center.copy(at);
      sphere.radius = loose || stray || this.arrangement !== "scatter" ? 0.11 : 0.09;
      if (!ray.intersectSphere(sphere, hit)) continue;
      const distance = hit.distanceTo(ray.origin);
      if (!best || distance < best.distance - 0.002) best = { n: issue.n, distance };
    }
    return best;
  }

  grab(n: number): boolean {
    const item = this.items.get(n);
    if (!item || item.mode === "leaving") return false;
    this.held = item;
    item.mode = "held";
    item.wait = item.binned = 0;
    this.hand.copy(item.at);
    this.handVelocity.set(0, 0, 0);
    this.settled = false;
    return true;
  }

  drag(to: Vector3, turn: Quaternion): void {
    // 手伸不出屋子
    const x = ROOM.x - 0.06;
    const z = ROOM.z - 0.06;
    this.hand.set(MathUtils.clamp(to.x, -x, x), MathUtils.clamp(to.y, 0.03, ROOM.h - 0.05), MathUtils.clamp(to.z, -z, z));
    this.handTurn.copy(turn);
  }

  /**
   * 从 `eye` 看过去,松手时指着(或正甩向)谁。
   * 手里的纸只在正对镜头的平面里移动,手势本身没有纵深,得靠视线判断扔给谁。
   */
  private aim(eye: Vector3, obstacles: readonly Obstacle[]): Vector3 | null {
    const steps = 24;
    sight.origin.copy(eye);
    for (let i = 0; i <= steps; i++) {
      lean.copy(this.hand).addScaledVector(this.handVelocity, (i / steps) * AIM_AHEAD);
      sight.direction.subVectors(lean, eye).normalize();
      let best: Vector3 | null = null;
      let nearest = Number.POSITIVE_INFINITY;
      for (const { at, r } of [...obstacles, RIM]) {
        const along = lean.subVectors(at, eye).dot(sight.direction);
        // 坐在他位置上时,他的身体就在眼前,不算目标
        if (along < 0.3 || along >= nearest || sight.distanceSqToPoint(at) > (r + AIM_SLACK) ** 2) continue;
        nearest = along;
        best = at;
      }
      if (best) return best;
    }
    return null;
  }

  /**
   * 松手,返回是否扔了出去。
   * - `tap`:只是点了一下,弹回原处,手抖的几个像素不算挪动。
   * - `place`:减少动态效果时,就近放在手底下。
   * - `throw`:指着人、猫或纸篓就揉成团扔过去;否则够快就顺手甩出去,慢慢放则飘落。
   */
  drop(how: "tap" | "place" | "throw", eye: Vector3, obstacles: readonly Obstacle[]): boolean {
    const item = this.held;
    if (!item) return false;
    this.held = null;
    if (how === "tap") {
      item.mode = "spring";
      item.crumpleTo = 0;
      return false;
    }
    if (how === "place") {
      item.at.copy(this.hand);
      this.settle(item);
      return false;
    }
    item.mode = "free";
    const aim = this.aim(eye, obstacles);
    if (aim) {
      const flight = Math.min(0.6, Math.max(0.35, item.at.distanceTo(aim) * 0.2));
      item.velocity.subVectors(aim, item.at).divideScalar(flight);
      item.velocity.y += (GRAVITY * flight) / 2;
      item.crumpleTo = 1;
      return true;
    }
    item.velocity.copy(this.handVelocity).multiplyScalar(1.25).clampLength(0, MAX_THROW);
    const thrown = item.velocity.length() > 1.5;
    item.crumpleTo = thrown ? 1 : 0;
    // 往前送一点弧线,手感才像投篮
    if (thrown) item.velocity.y += 1.1;
    return thrown;
  }

  read(n: number | null, at?: Vector3, turn?: Quaternion): void {
    const item = n === null ? undefined : this.items.get(n);
    if (!item || !at || !turn) {
      if (this.reading) this.settled = false;
      this.reading = null;
      return;
    }
    if (this.reading?.n !== item.issue.n) this.page.draw(item.issue, this.repo, this.copy);
    this.reading = { n: item.issue.n, at, turn };
    this.settled = false;
  }

  // ── 每帧 ──

  private place(item: Paper, time: number, field: Vector3 | null, still: boolean, eye: Vector3): void {
    if (this.reading?.n === item.issue.n) {
      target.copy(this.reading.at);
      facing.copy(this.reading.turn);
      return;
    }
    if (item.storming) {
      const k = (item.rank + 0.5) / Math.max(1, this.items.size);
      const angle = k * 31 + time * (0.5 + 0.35 * hash(item.issue.n, 11));
      // 绕着屋子中央转,让开他和镜头;高度来回升降,不会到顶后一起掉下来
      const radius = 0.4 + 0.85 * hash(item.issue.n, 12);
      const phase = (hash(item.issue.n, 13) + time * 0.05) % 1;
      target.set(-0.6 + Math.cos(angle) * radius, 0.35 + 2.1 * (1 - Math.abs(2 * phase - 1)), -0.3 + Math.sin(angle) * radius * 1.1);
      keepClear(target, eye);
      facing.setFromAxisAngle(lean.set(Math.cos(k * 40), 0.4, Math.sin(k * 40)).normalize(), time * (0.8 + k) + k * 20);
      return;
    }
    if (item.stray || (item.loose && this.arrangement === "scatter")) {
      target.copy(item.home);
    } else {
      const [x, y, z] = STACKS[item.stack];
      const { n } = item.issue;
      target.set(x + (hash(n, 14) - 0.5) * 0.035, y + 0.002 + item.ply * PLY, z + (hash(n, 15) - 0.5) * 0.035);
    }
    facing.setFromAxisAngle(Y_AXIS, item.turnHome);
    const low = target.y <= 0.2;
    // 回家走弧线,越过家具而不是穿过去;`still` 一步到位,没有路程
    if (!still) target.y += Math.min(0.9, 2 * Math.hypot(target.x - item.at.x, target.z - item.at.z));
    if (!field || !low) return;
    const dx = target.x - field.x;
    const dz = target.z - field.z;
    const distance = Math.hypot(dx, dz);
    if (distance >= FIELD_RADIUS || distance < 1e-4) return;
    const push = 1 - distance / FIELD_RADIUS;
    target.y += push * push * 0.13;
    facing.premultiply(spin.setFromAxisAngle(lean.set(dz / distance, 0, -dx / distance), push * 0.6));
  }

  /** `eye` 是镜头位置:风暴里的纸会让开它。 */
  update(dt: number, time: number, hovered: number | null, field: Vector3 | null, obstacles: readonly Obstacle[], still: boolean, eye: Vector3): void {
    this.atlas.flush(dt);
    if (this.settled && !field && hovered === null) return;
    const drag = Math.exp(-DAMPING * dt);
    const ease = still ? 1 : 1 - Math.exp(-dt * 8);
    let moving = false;
    for (const item of this.items.values()) {
      const { at, velocity } = item;
      const reading = this.reading?.n === item.issue.n;
      const lit_ = item.issue.n === hovered ? 1 : 0;
      item.grow += (1 - item.grow) * ease;
      item.crumple += ((reading || item.mode === "held" ? 0 : item.crumpleTo) - item.crumple) * (still ? 1 : 1 - Math.exp(-dt * 16));
      if (item.crumple > 0.004 && item.crumple < 0.996) moving = true;

      if (item.mode === "leaving") {
        item.leaving += still ? 1 : dt / 0.9;
        moving = true;
        if (item.leaving >= 1) {
          this.remove(item);
          continue;
        }
        target.set(BASKET.x, BASKET.h * 0.6, BASKET.z);
        lean.lerpVectors(at, target, item.leaving);
        lean.y += Math.sin(item.leaving * Math.PI) * 0.8;
        this.write(item, lean, 0);
        continue;
      }
      if (item.mode === "held") {
        lean.copy(at);
        at.lerp(this.hand, still ? 1 : 1 - Math.exp(-dt * 20));
        // 手速取平滑值:松手瞬间的抖动不会变成离谱的初速度
        if (dt > 0) this.handVelocity.lerp(lean.subVectors(at, lean).divideScalar(dt), 0.35);
        item.turn.slerp(this.handTurn, ease);
        moving = true;
      } else if (item.mode === "free") {
        const steps = Math.max(1, Math.ceil(dt / FLIGHT_STEP));
        for (let i = 0; i < steps && item.mode === "free"; i++) this.fly(item, dt / steps, time, obstacles);
        moving = true;
      } else {
        // 轮到它动身之前维持原样:在摞里的不动,在风暴里的继续转,不会僵在半空
        const waiting = item.wait > 0 && !still;
        if (waiting) {
          item.wait -= dt;
          moving = true;
        } else item.storming = !item.stray && this.arrangement === "storm";
        if (waiting && !item.storming) {
          this.write(item, at, lit_, reading);
          continue;
        }
        this.place(item, time, field, still, eye);
        if (lit_ && !reading && !item.storming) target.y += 0.02;
        if (still) at.copy(target);
        else {
          velocity.addScaledVector(lean.subVectors(target, at), STIFFNESS * dt).multiplyScalar(drag);
          at.addScaledVector(velocity, dt);
          if (item.storming && !reading) {
            // 目标绕到另一侧时弹簧会抄近路,镜头也会走进纸堆:纸本身也要往外让
            keepClear(lean.copy(at), eye);
            at.lerp(lean, 1 - Math.exp(-dt * 30));
          }
        }
        item.turn.slerp(facing, ease);
        if (reading || velocity.lengthSq() > 1e-5 || at.distanceToSquared(target) > 1e-7) moving = true;
      }
      this.write(item, at, lit_, reading);
    }
    // 空闲槽位从小号先分配:只画到最后一个在用的
    let used = 0;
    for (const { slot } of this.items.values()) used = Math.max(used, slot + 1);
    this.mesh.count = used;
    this.mesh.instanceMatrix.needsUpdate = true;
    this.sheet.needsUpdate = true;
    this.settled = !moving && !field && hovered === null && this.arrangement !== "storm";
  }

  private write(item: Paper, at: Vector3, highlight: number, reading = false): void {
    matrix.compose(at, item.turn, scale.setScalar(item.grow));
    this.mesh.setMatrixAt(item.slot, matrix);
    this.sheet.setXYZW(item.slot, reading ? -1 : item.slot % CELLS, item.crumple, hash(item.issue.n, 4) * 12, highlight);
  }

  private fly(item: Paper, dt: number, time: number, obstacles: readonly Obstacle[]): void {
    const { at, velocity } = item;
    if (item.binned > 0) {
      // 在篓里停一拍,展开,再跳出来
      item.binned -= dt;
      if (item.binned > 0) return;
      item.mode = "spring";
      item.crumpleTo = 0;
      velocity.set(0.6, 5.5, 1);
      return;
    }
    const before = at.y;
    if (item.crumpleTo > 0.5) {
      velocity.y -= GRAVITY * dt;
      item.turn.multiply(spin.setFromAxisAngle(lean.set(0.7, 0.4, 0.6).normalize(), dt * 9));
    } else {
      // 整张纸下落:左右飘
      velocity.multiplyScalar(Math.exp(-dt * 2.6));
      velocity.y -= 2.4 * dt;
      const sway = time * 4 + item.rank;
      velocity.x += Math.sin(sway) * 1.5 * dt;
      item.turn.slerp(facing.setFromAxisAngle(Y_AXIS, item.turnHome), dt * 2).multiply(spin.setFromAxisAngle(lean.set(0, 0, 1), Math.cos(sway) * dt * 1.4));
    }
    at.addScaledVector(velocity, dt);

    if (before >= BASKET.h && at.y < BASKET.h && velocity.y < 0) {
      const cos = Math.cos(BASKET.turn);
      const sin = Math.sin(BASKET.turn);
      const dx = at.x - BASKET.x;
      const dz = at.z - BASKET.z;
      if (Math.abs(dx * cos - dz * sin) < BASKET.rx && Math.abs(dx * sin + dz * cos) < BASKET.rz) {
        at.set(BASKET.x, BASKET.h * 0.5, BASKET.z);
        item.binned = 0.6;
        this.onThrow("reject");
        return;
      }
    }
    for (const { at: center, r, result } of obstacles) {
      lean.subVectors(at, center);
      const distance = lean.length();
      if (distance > r + BALL || distance < 1e-4) continue;
      lean.divideScalar(distance);
      at.copy(center).addScaledVector(lean, r + BALL);
      const into = velocity.dot(lean);
      if (into < 0) velocity.addScaledVector(lean, -1.5 * into);
      if (into < -1) this.onThrow(result);
    }
    for (const axis of ["x", "z"] as const) {
      const wall = ROOM[axis] - 0.06;
      if (Math.abs(at[axis]) < wall) continue;
      at[axis] = Math.sign(at[axis]) * wall;
      velocity[axis] *= -0.4;
    }
    if (at.y > ROOM.h - 0.08) {
      at.y = ROOM.h - 0.08;
      velocity.y *= -0.3;
    }
    const surface = surfaceUnder(at.x, at.z, before);
    const rest = (surface ?? groundAt(at.x, at.z)) + (item.crumple > 0.5 ? BALL * 0.8 : 0.004);
    if (at.y > rest || velocity.y > 0) return;
    at.y = rest;
    velocity.set(velocity.x * 0.6, -velocity.y * 0.34, velocity.z * 0.6);
    if (velocity.length() > 0.35) return;
    const ball = item.crumpleTo > 0.5;
    this.settle(item);
    if (surface === null) this.onFloor?.(item.home, ball);
  }

  /** 停在哪就留在哪,慢慢展开;压着家具、纸摞或他的脚时挪到最近的空地。 */
  private settle(item: Paper): void {
    const { x, y, z } = item.at;
    const surface = surfaceUnder(x, z, y);
    if (surface === null) clearing(item.issue.n, x, z, item.home);
    else item.home.set(x, surface + 0.004, z);
    item.stray = true;
    item.storming = false;
    item.mode = "spring";
    item.crumpleTo = 0;
    this.settled = false;
  }

  dispose(): void {
    this.mesh.geometry.dispose();
    this.mesh.dispose();
    this.material.dispose();
    this.atlas.texture.dispose();
    this.page.texture.dispose();
  }
}
