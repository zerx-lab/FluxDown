/**
 * 房间:把一帧 `RoomFrame` 变成画面,并承接所有「动手」的操作。
 * 不碰 DOM 事件与渲染循环(那些在 stage.ts),便于离屏渲染核对。
 */
import { Box3, Matrix4, Mesh, Quaternion, Ray, Scene, Vector3, type PerspectiveCamera, type WebGLRenderer } from "three";
import { rainfall, type Mood, type RoomFrame, type RoomPayload, type RoomTarget } from "@/lib/room";
import type { Assets } from "./assets";
import { Board } from "./board";
import { Cat } from "./cat";
import { buildInterior, type Interior } from "./interior";
import { Lighting, STRIP_COLORS, type LightName } from "./lighting";
import type { PageCopy } from "./paper-art";
import { Papers, type Arrangement, type Obstacle, type ThrowResult } from "./papers";
import { Person } from "./person";
import { Post } from "./post";
import { Boxes, PHOTOS, Props } from "./props";
import { Swing } from "./swing";
import { Screens } from "./screens";
import { BLOBS, createShared } from "./shading";
import { Boombox } from "./boombox";
import { Sound } from "./sound";
import { BASKET, BOARD, CHAIR, CLOCK, DESK, LAMP_BULB, MONITOR, PC, PENDANT, ROOM, WINDOW, isFree } from "./space";
import { Terminal, type OutsideAction, type RoomAction } from "./terminal";
import { WindowView } from "./window";
import { Watering, type PlantState } from "./watering";

export interface WorldEvents {
  onThrow(result: ThrowResult): void;
  onAction(action: OutsideAction): void;
  onPlant(state: PlantState): void;
  /** 纸的摆法变了:按钮与终端命令都会改 */
  onArrange(arrangement: Arrangement): void;
}

export interface Quality {
  shadow: number;
  samples: number;
  /** 隔几帧更新一次阴影 */
  shadowEvery: number;
}

const LEVELS: Record<Mood, Record<LightName, number>> = {
  coding: { lamp: 1, pendant: 0.75, window: 1.15, screen: 1, strip: 1 },
  building: { lamp: 0.85, pendant: 0.75, window: 1.15, screen: 1.1, strip: 1 },
  phone: { lamp: 0.9, pendant: 0.95, window: 1.15, screen: 0.55, strip: 1 },
  sleeping: { lamp: 0, pendant: 0.07, window: 1.2, screen: 0.12, strip: 0.55 },
};
/** 开场依次亮灯:[灯, 秒] */
const REVEAL: readonly (readonly [LightName, number])[] = [["window", 0.1], ["strip", 1], ["screen", 1.5], ["lamp", 2.3], ["pendant", 2.9]];

type Fixed = Exclude<RoomTarget, { n: number }>["kind"];

const box = (x0: number, y0: number, z0: number, x1: number, y1: number, z1: number) => new Box3(new Vector3(x0, y0, z0), new Vector3(x1, y1, z1));

/** 会挡住地板的家具,取模型的大致外形 */
const OCCLUDERS: readonly Box3[] = [
  box(DESK.x - DESK.w / 2, DESK.y - 0.1, DESK.z - DESK.d / 2, DESK.x + DESK.w / 2, DESK.y, DESK.z + DESK.d / 2),
  // 单椅:坐垫连扶手、斜靠墙角的椅背
  box(-2.1, 0.3, 0.66, -1.1, 0.78, 1.62),
  box(-2.26, 0.78, 1.2, -1.58, 1.17, 1.84),
  // 矮柜
  box(-0.87, 0, 1.75, 1.57, 0.69, 2.27),
  // 架子
  box(0.72, 0, -2.28, 2.55, 1.04, -1.72),
];
/** 他的椅子朝向书桌时的坐垫与椅背;椅子会转,判断时换到椅子自己的坐标里 */
const CHAIR_PARTS: readonly Box3[] = [
  box(CHAIR.x - 0.29, CHAIR.seat - 0.1, CHAIR.z - 0.24, CHAIR.x + 0.29, CHAIR.seat + 0.03, CHAIR.z + 0.3),
  box(CHAIR.x - 0.24, CHAIR.seat + 0.03, CHAIR.z + 0.19, CHAIR.x + 0.24, 1.13, CHAIR.z + 0.42),
];
/** 坐着的他连椅背的大致外形:隔着他点不到桌上的杯子 */
const SITTER = box(CHAIR.x - 0.3, 0.4, CHAIR.z - 0.3, CHAIR.x + 0.3, 1.36, CHAIR.z + 0.3);
/** 离他的头比这更近(米)就藏起头和上身,否则会从里面看见它们 */
const INSIDE_HEAD = 0.45;

export class World {
  readonly scene = new Scene();
  readonly shared = createShared();
  readonly dev: Person;
  readonly cat: Cat;
  readonly papers: Papers;
  readonly boxes: Boxes;
  readonly board: Board;
  readonly view: WindowView;
  readonly terminal: Terminal;
  readonly screens: Screens;
  readonly sound = new Sound();
  private readonly boombox = new Boombox();
  readonly lighting: Lighting;
  readonly post: Post;
  private readonly props: Props;
  private readonly interior: Interior;
  private readonly leafSway = new Swing(5.2, 1.3);
  private readonly watering: Watering;
  /** 最近指着的是哪只咖啡杯 */
  private cup = 0;
  private readonly solids: readonly (readonly [Fixed, Box3])[];
  private readonly curtains = [box(0, 0, 0, 0, 0, 0), box(0, 0, 0, 0, 0, 0)];
  /** 访客手动开关过的灯;他换状态时作废 */
  private switched: Partial<Record<LightName, number>> = {};
  /** 屏幕是因为有人坐下才点亮的 */
  private wokeScreen = false;
  private stripColor = 0;
  /** 已经摆出来的状态;首帧之前为空 */
  private mood: Mood | null = null;
  private time = 0;
  private revealAt: number | null = null;
  private seated = false;
  private headShown = true;
  private hover: RoomTarget | null = null;
  private readonly floorPoint = new Vector3();
  private field: Vector3 | null = null;
  private shadowClock = 0;
  private devLook: Vector3 | null = null;
  /** 猫走路要绕开的膝、踝与脚尖 */
  private readonly legs = Array.from({ length: 6 }, () => new Vector3());
  private readonly point = new Vector3();
  /** 最近一次拾取用的视线 */
  private readonly aim = new Ray();
  private readonly chairAim = new Ray();
  private readonly toChair = new Matrix4();

  constructor(
    private readonly renderer: WebGLRenderer,
    assets: Assets,
    private payload: RoomPayload,
    private frame: RoomFrame,
    copy: PageCopy,
    private readonly events: WorldEvents,
    private readonly quality: Quality,
  ) {
    const { shared, scene } = this;
    this.post = new Post(renderer, quality.samples, 2.1);
    this.watering = new Watering(shared, events.onPlant);
    this.interior = buildInterior(assets, shared, this.leafSway, this.watering);
    this.lighting = new Lighting(renderer, scene, shared, quality.shadow);
    this.view = new WindowView(assets.city, this.interior.curtains, assets.tiles.curtain, shared);
    this.dev = new Person(assets, shared, this.interior.chair);
    this.cat = new Cat(assets.cat, shared);
    this.papers = new Papers(shared, payload.repo.name, copy, (result) => this.landed(result));
    this.papers.onFloor = (at, ball) => {
      this.sound.paper(0.5);
      if (ball) this.cat.fetch(at);
    };
    this.cat.onPounce = () => this.sound.paper(0.8);
    this.boxes = new Boxes(assets.box, shared);
    this.board = new Board(shared);
    this.props = new Props(shared);
    this.terminal = new Terminal(
      () => ({ payload: this.payload, frame: this.frame }),
      (action) => this.act(action),
    );
    this.screens = new Screens(this.interior.screens.main, this.interior.screens.side, payload, this.terminal);
    this.dev.onKey = () => {
      this.screens.keystroke();
      this.sound.key();
    };
    scene.add(this.interior.root, ...this.view.group, this.dev.root, this.cat.root, this.papers.mesh, this.boxes.group, this.board.mesh, this.props.group, this.watering.group);
    scene.add(this.boombox.group);
    // 除台灯外的部件不会移动
    this.interior.root.matrixAutoUpdate = false;

    const hood = LAMP_BULB;
    this.solids = [
      ["lamp", box(-1.72, 0.74, -2.2, hood.x + 0.14, hood.y + 0.24, hood.z + 0.14)],
      ["pendant", box(PENDANT.x - 0.24, 1.98, PENDANT.z - 0.24, PENDANT.x + 0.24, ROOM.h, PENDANT.z + 0.24)],
      ["desk", box(MONITOR.x - 0.42, MONITOR.y - 0.19, -2.12, MONITOR.x + 0.42, MONITOR.y + 0.19, -1.94)],
      ["desk", box(-0.29, 0.86, -2.08, 0.05, 1.46, -1.88)],
      ["desk", box(-1, DESK.y, -1.76, -0.62, 0.8, -1.58)],
      ["board", box(BOARD.x - BOARD.w / 2, BOARD.y - BOARD.h / 2, -2.3, BOARD.x + BOARD.w / 2, BOARD.y + BOARD.h / 2, BOARD.z + 0.01)],
      ["clock", box(CLOCK.x - CLOCK.r, CLOCK.y - CLOCK.r, -2.3, CLOCK.x + CLOCK.r, CLOCK.y + CLOCK.r, CLOCK.z + 0.02)],
      ["runs", box(PC.x - 0.11, 0, -2.2, PC.x + 0.11, 0.48, PC.z + 0.01)],
      ["bin", box(BASKET.x - 0.24, 0, BASKET.z - 0.22, BASKET.x + 0.24, BASKET.h + 0.03, BASKET.z + 0.22)],
      ["strip", box(-1.5, DESK.y, -2.3, 0, 0.8, -2.24)],
      ["boombox", box(0.88, 0.52, -2.14, 1.46, 0.9, -1.93)],
      ["plant", box(-2.62, WINDOW.y0, -1.36, -2.2, 1.32, -0.92)],
      ["release", box(0.05, 1.16, 2.26, 0.65, 2, 2.3)],
      ["window", box(WINDOW.x - 0.05, WINDOW.y0, WINDOW.z0, WINDOW.x + 0.04, WINDOW.y1, WINDOW.z1)],
    ];
  }

  // ── 数据 ──

  apply(payload: RoomPayload, frame: RoomFrame, instant: boolean): void {
    this.payload = payload;
    this.frame = frame;
    this.papers.apply(frame, instant);
    this.boxes.apply(frame, instant);
    this.board.apply(frame);
    this.props.apply(payload, frame);
    this.screens.apply(payload, frame);
    this.view.setStars(payload.repo.stars);
    this.view.setHour(frame.hour);
    const rain = rainfall(frame);
    this.view.setRain(rain, instant);
    this.sound.setRain(rain);
    if (this.mood !== frame.mood) {
      this.mood = frame.mood;
      this.dev.setMood(frame.mood, instant);
      if (frame.mood === "sleeping") this.cat.nap();
      this.switched = {};
      this.wokeScreen = false;
      if (this.seated) this.wakeScreen();
      this.relight(instant);
    }
  }

  private levelOf(name: LightName): number {
    const base = LEVELS[this.frame.mood][name];
    const level = this.switched[name] === undefined ? base : (this.switched[name] ?? 0) * Math.max(base, name === "pendant" ? 0.9 : 0.8);
    return name === "window" ? level * (1 - 0.76 * this.view.closed) : level;
  }

  private relight(instant: boolean): void {
    if (this.revealAt !== null) return;
    for (const [name] of REVEAL) this.lighting.set(name, this.levelOf(name), instant);
  }

  /** 开场:先是一间只有窗外灯火的黑屋子,然后灯一盏盏亮起来。 */
  playReveal(): void {
    this.revealAt = this.time;
    this.post.fade = 0;
    for (const [name] of REVEAL) this.lighting.set(name, 0, true);
  }

  private reveal(still: boolean): void {
    if (this.revealAt === null) return;
    if (still) {
      // 暂停后时间不走:直接亮完,不停在半黑的屋子里
      this.revealAt = null;
      this.post.fade = 1;
      this.relight(true);
      return;
    }
    const t = this.time - this.revealAt;
    this.post.fade = Math.min(1, t / 0.9);
    let done = true;
    for (const [name, at] of REVEAL) {
      if (t < at) {
        done = false;
        continue;
      }
      // 台灯是老式灯泡:闪两下才亮
      const flicker = name === "lamp" && t < at + 0.32 ? (Math.sin((t - at) * 70) > 0.2 ? 0.9 : 0.15) : 1;
      this.lighting.set(name, this.levelOf(name) * flicker);
      if (name === "lamp" && t < at + 0.32) done = false;
    }
    if (done) this.revealAt = null;
  }

  // ── 动手 ──

  toggle(name: LightName): void {
    const now = this.lighting.channels[name].target;
    this.switched[name] = now > 0.05 ? 0 : 1;
    if (name === "screen") {
      this.screens.power = this.switched[name] ? 1 : 0;
      this.wokeScreen = false;
    }
    this.relight(false);
    this.sound.click();
    if (name === "lamp" && this.dev.current !== "sleeping") this.dev.notify(LAMP_BULB, 1.4);
  }

  cycleStrip(): void {
    this.stripColor = (this.stripColor + 1) % STRIP_COLORS.length;
    this.lighting.tint("strip", STRIP_COLORS[this.stripColor]);
    this.sound.click();
  }

  toggleCurtain(): void {
    this.setCurtain(this.view.closedTarget > 0.5 ? 0 : 1);
  }

  setCurtain(closed: number): void {
    this.view.closedTarget = Math.min(1, Math.max(0, closed));
    this.sound.curtain();
  }

  arrange(arrangement: Arrangement): void {
    this.papers.arrange(arrangement);
    this.events.onArrange(arrangement);
    this.sound.paper(2);
    if (arrangement === "storm") this.dev.notify(this.point.set(0.4, 1.8, 0.2).clone(), 3);
  }

  greet(from: Vector3): void {
    this.dev.notify(from.clone(), 3.4, true);
    // 举着手机时只抬头;站到他面前了也不挥手,免得挡住脸
    const free = this.dev.current === "coding" || this.dev.current === "building";
    if (free && from.distanceTo(this.dev.head) > 1.6) this.dev.play("wave");
  }

  /** 给植物浇水。`eye`:浇水时访客的眼睛;`wait`:还要几秒才走到跟前。 */
  water(eye: Vector3, wait: number, still: boolean): void {
    this.leafSway.nudge();
    if (this.watering.start(eye, wait, still)) this.sound.pour(wait + 1.1, 2.4);
  }

  /** 点了咖啡杯:杯子蹦一下,热气旺起来。 */
  serve(): void {
    this.props.serve(this.cup);
    this.sound.clink();
  }

  /** 跟猫打招呼:叫一声,或者翻个肚皮。 */
  greetCat(): void {
    if (this.cat.greet(this.eye) === "meow") this.sound.meow();
  }

  private act(action: RoomAction): void {
    switch (action.do) {
      case "lamp":
      case "pendant":
        this.toggle(action.do);
        return;
      case "strip":
        this.cycleStrip();
        return;
      case "curtain":
        this.toggleCurtain();
        return;
      case "cat":
        this.sound.meow();
        this.cat.call(CAT_CALL);
        return;
      case "storm":
      case "scatter":
        this.arrange(action.do);
        return;
      case "tidy":
        this.arrange("stack");
        return;
      default:
        this.events.onAction(action);
    }
  }

  /** 松开手里的纸;返回是否扔了出去。`tap`:只是点了一下,纸回原处;`still`:动画停着,直接放在手底下。 */
  release(tap: boolean, still: boolean): boolean {
    return this.papers.drop(tap ? "tap" : still ? "place" : "throw", this.eye, this.obstacles);
  }

  private landed(result: ThrowResult): void {
    this.sound.thud();
    if (result === "hit") {
      this.dev.notify(this.eye, 3);
      this.dev.play("look");
    } else if (result === "cat") this.greetCat();
    this.events.onThrow(result);
  }

  /** 终端要看得清:屏幕太暗就点亮,起身后还原。 */
  private wakeScreen(): void {
    if (this.levelOf("screen") >= 0.6) return;
    this.switched.screen = 1;
    this.wokeScreen = true;
  }

  /** 坐到他的位置上:屏幕切成终端。头等镜头真的到了跟前才藏(见 update)。 */
  sit(seated: boolean): void {
    this.seated = seated;
    this.screens.seated = seated;
    this.screens.touch();
    const woke = this.wokeScreen;
    if (seated) this.wakeScreen();
    else if (woke) {
      this.wokeScreen = false;
      delete this.switched.screen;
    }
    // 重设灯光会重拍环境探针:没变就不动
    if (woke !== this.wokeScreen) this.relight(false);
  }

  // ── 拾取 ──

  private readonly eye = new Vector3();
  /** 纸能砸到的:人的头和躯干、猫 */
  private obstacles: readonly Obstacle[] = [];

  pick(ray: Ray): RoomTarget | null {
    this.aim.copy(ray);
    let best: RoomTarget | null = null;
    let nearest = Number.POSITIVE_INFINITY;
    const consider = (target: RoomTarget, distance: number) => {
      if (distance >= nearest) return;
      nearest = distance;
      best = target;
    };
    const hit = new Vector3();
    const sphere = (center: Vector3, radius: number, target: RoomTarget) => {
      const along = hit.subVectors(center, ray.origin).dot(ray.direction);
      if (along > 0 && ray.distanceSqToPoint(center) < radius * radius) consider(target, along - radius);
    };
    for (const [kind, bounds] of this.solids) {
      if (this.seated && kind === "desk") continue;
      if (ray.intersectBox(bounds, hit)) consider({ kind }, hit.distanceTo(ray.origin));
    }
    const { closed } = this.view;
    const reach = 0.46 + closed * 0.75;
    this.curtains[0].min.set(-2.36, 0.05, WINDOW.z0 - 0.48);
    this.curtains[0].max.set(-2.18, 2.45, WINDOW.z0 - 0.48 + reach);
    this.curtains[1].min.set(-2.36, 0.05, WINDOW.z1 + 0.52 - reach);
    this.curtains[1].max.set(-2.18, 2.45, WINDOW.z1 + 0.52);
    for (const bounds of this.curtains) if (ray.intersectBox(bounds, hit)) consider({ kind: "curtain" }, hit.distanceTo(ray.origin));
    if (!this.seated) for (const [bone, radius] of this.dev.body) sphere(bone.getWorldPosition(this.point), radius + 0.03, { kind: "dev" });
    for (const [bone, radius] of this.cat.body) sphere(bone.getWorldPosition(this.point), radius + 0.05, { kind: "cat" });
    for (const [n] of this.boxes.items) if (this.boxes.anchor(n, this.point)) sphere(this.point, 0.13, { kind: "pr", n });
    for (let i = 0; i < this.props.people; i++) sphere(this.props.photoAt(i, this.point), PHOTOS.dx * 0.48, { kind: "person", n: i });
    const behind = !this.seated && ray.intersectBox(SITTER, hit) ? hit.distanceTo(ray.origin) : Number.POSITIVE_INFINITY;
    for (let i = 0; i < this.props.cupTotal; i++) {
      if (this.props.cupAt(i, this.point).distanceTo(ray.origin) > behind) continue;
      const before = nearest;
      sphere(this.point, 0.07, { kind: "cups" });
      if (nearest < before) this.cup = i;
    }
    const paper = this.papers.pick(ray);
    if (paper) consider({ kind: "issue", n: paper.n }, paper.distance);
    return best;
  }

  /** 引线指向的世界坐标。 */
  anchor(target: RoomTarget, out: Vector3): boolean {
    switch (target.kind) {
      case "issue": {
        const item = this.papers.items.get(target.n);
        if (item) out.copy(item.at).y += 0.03;
        return item !== undefined;
      }
      case "pr":
        return this.boxes.anchor(target.n, out);
      case "person":
        this.props.photoAt(target.n, out);
        return true;
      case "dev":
        out.copy(this.dev.head).y += 0.2;
        return true;
      case "cat":
        this.cat.body[2][0].getWorldPosition(out).y += 0.12;
        return true;
      case "cups":
        this.props.cupAt(this.cup, out).y += 0.08;
        return true;
      case "curtain":
        out.set(-2.2, 1.6, WINDOW.z0 - 0.2);
        return true;
      case "desk":
        out.set(MONITOR.x, MONITOR.y + 0.2, MONITOR.z);
        return true;
      default: {
        const found = this.solids.find(([kind]) => kind === target.kind);
        if (!found) return false;
        found[1].getCenter(out).y = found[1].max.y;
        return true;
      }
    }
  }

  setHover(target: RoomTarget | null): void {
    this.hover = target;
    if (target?.kind === "person") this.props.nudgePhoto(target.n);
    if (target?.kind === "plant") this.leafSway.nudge();
    if (target?.kind === "curtain") this.view.brush();
  }

  /** 视线到地面这一点之间没有家具挡着。 */
  floorVisible(ray: Ray, ground: Vector3): boolean {
    const reach = ray.origin.distanceToSquared(ground);
    const blocked = (along: Ray, parts: readonly Box3[]) => parts.some((part) => along.intersectBox(part, this.point) !== null && this.point.distanceToSquared(along.origin) < reach);
    if (blocked(ray, OCCLUDERS)) return false;
    this.toChair.copy(this.interior.chair.matrixWorld).invert();
    return !blocked(this.chairAim.copy(ray).applyMatrix4(this.toChair), CHAIR_PARTS);
  }

  /** 光标落在地板上的点;不在地板上时传 null。被家具挡住或压在家具下的点不算。 */
  setFloor(point: Vector3 | null, laser: boolean): void {
    this.field = point && isFree(point.x, point.z, 0.05) && this.floorVisible(this.aim, point) ? this.floorPoint.copy(point) : null;
    const dot = laser ? this.field : null;
    this.props.laser.visible = dot !== null;
    if (dot) this.props.laser.position.set(dot.x, 0.03, dot.z);
    this.cat.chase(dot);
  }

  /** 让开发者看向访客。 */
  watch(at: Vector3 | null): void {
    this.devLook = at;
  }

  // ── 每帧 ──

  update(dt: number, still: boolean, camera: PerspectiveCamera, pixelScale: number): void {
    const { frame, shared } = this;
    // 暂停时动一下光标也会画几帧:时间不走,雨和漫天的纸才不会跟着挪
    if (!still) this.time += dt;
    shared.uTime.value = this.time;
    this.eye.copy(camera.position);
    this.reveal(still);
    this.leafSway.update(dt, still);
    this.watering.update(dt, still);
    if (this.devLook) this.dev.notify(this.devLook, 0.4);
    this.dev.update(dt, still, this.seated);
    const headShown = this.eye.distanceTo(this.dev.head) > INSIDE_HEAD;
    if (headShown !== this.headShown) {
      this.headShown = headShown;
      this.dev.setHeadVisible(headShown);
    }
    this.legs.forEach((at, i) => this.dev.legs[i].getWorldPosition(at));
    this.cat.update(dt, camera.position, still, this.legs);
    if (!this.dev.phoneLight(this.lighting.screen)) this.lighting.aimScreen();
    this.lighting.update(dt, still);
    const { music } = this.sound;
    music.spectrum.update(dt, still);
    // 灯带跟着鼓点亮一下
    shared.uStrip.value.multiplyScalar(1 + music.spectrum.beat * 0.45);
    this.boombox.update(dt, still, music, camera);

    this.obstacles = [
      { at: this.dev.head, r: 0.15, result: "hit" },
      { at: this.dev.body[1][0].getWorldPosition(new Vector3()), r: 0.22, result: "hit" },
      { at: this.cat.body[0][0].getWorldPosition(new Vector3()), r: 0.13, result: "cat" },
    ];
    this.papers.update(dt, this.time, this.hover?.kind === "issue" ? this.hover.n : null, this.field, this.obstacles, still, this.eye);
    this.boxes.update(dt, this.hover?.kind === "pr" ? this.hover.n : null, still);
    this.props.update(dt, this.time, frame, frame.hour, still);
    this.screens.power = this.lighting.channels.screen.level > 0.03 ? Math.min(1, 0.25 + this.lighting.channels.screen.level) : 0;
    this.board.power = this.lighting.channels.strip.level;
    this.screens.update(dt, this.time, still);
    const sliding = this.view.sliding;
    this.view.update(dt, still, pixelScale, this.scene.environment);
    // 帘子拉到哪,窗光就暗到哪
    this.lighting.gradual = sliding;
    if (sliding) this.relight(false);
    this.sound.purring(this.cat.doing === "love" || (this.cat.asleep && this.hover?.kind === "cat"));

    const blobs = shared.uBlobs.value;
    let i = 0;
    for (const [bone, radius] of [...this.dev.body, ...this.cat.body]) {
      if (i >= BLOBS - 1) break;
      bone.getWorldPosition(this.point);
      blobs[i++].set(this.point.x, this.point.y, this.point.z, radius);
    }
    blobs[i].set(CHAIR.x, 0.42, CHAIR.z, 0.2);
  }

  render(camera: PerspectiveCamera): void {
    const { lighting, renderer, props } = this;
    this.shadowClock += 1;
    renderer.shadowMap.autoUpdate = false;
    renderer.shadowMap.needsUpdate = this.shadowClock % this.quality.shadowEvery === 0;
    lighting.capture([this.dev.root, this.cat.root, this.interior.chair, this.papers.mesh, this.watering.group, this.boombox.group, ...props.hiddenFromProbe]);
    this.post.render(this.scene, camera, this.time);
  }

  /** 某点朝向镜头举着的纸:位置与朝向。 */
  static facing(camera: PerspectiveCamera, distance: number, out: { at: Vector3; turn: Quaternion }): void {
    camera.getWorldDirection(out.at).multiplyScalar(distance).add(camera.position);
    out.turn.copy(camera.quaternion).multiply(TO_CAMERA);
  }

  dispose(): void {
    this.dev.dispose();
    this.cat.dispose();
    this.papers.dispose();
    this.boxes.dispose();
    this.board.dispose();
    this.props.dispose();
    this.watering.dispose();
    this.screens.dispose();
    this.view.dispose();
    this.lighting.dispose();
    this.post.dispose();
    this.sound.dispose();
    this.boombox.dispose();
    this.interior.root.traverse((object) => {
      if (object instanceof Mesh) object.geometry.dispose();
    });
  }
}

/** 纸面(+y)转向镜头(相机系 +z),页眉朝上 */
const TO_CAMERA = new Quaternion().setFromAxisAngle(new Vector3(1, 0, 0), Math.PI / 2);
/** 在终端里叫猫时它跑来坐下的地方:椅子旁边,他转到哪个朝向都伸不到腿的位置 */
const CAT_CALL = new Vector3(0.15, 0, -0.3);
