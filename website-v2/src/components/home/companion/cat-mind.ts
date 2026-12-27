/**
 * 猫的行为,不碰 DOM:给它指针位置,它决定去哪、多快、面朝哪、看哪、用什么姿势。
 *
 * 坐标是视口像素,位置指四脚中心着地的那一点。页面被当作一块从斜上方看的地板(见 `PITCH`):
 * 上下移动对应走远走近,所以纵向距离按 `DEPTH` 折算后再算路程与朝向。
 */
import { STRIDE_LENGTH } from "./cat-format";
import type { Weights } from "./cat-pose";
import { clamp, damp, smoothstep, wrap } from "./math";

/** 俯视角(弧度),与着色器共用 */
export const PITCH = 0.5;
/** 地板上走一个单位,在屏幕纵向上占多少:比正投影的 sin(PITCH) 略大,上下跑时不显得慢 */
const DEPTH = 0.62;

/** 离指针超过 `CHASE` 才起身,走到 `REST` 就坐下;之间的空隙让人能把指针移到它身上 */
export const CHASE = 190;
export const REST = 92;
const ASLEEP_CHASE = 260;
const WALK_SPEED = 150;
const RUN_SPEED = 820;
/** 起跑前伏低的秒数 */
const WINDUP = 0.22;
/** 坐着多久没事就睡 */
const DROWSY = 18;
/** 睡下多久后画面不再变化,可以停帧 */
const STILL_AFTER = 2.5;
/** 步频上限(圈/秒):再快腿就糊成一团 */
const CADENCE = 4.4;

export interface Point {
  x: number;
  y: number;
}

type Act = "sit" | "windup" | "go" | "sleep" | "stretch";

export class CatMind {
  x = 0;
  y = 0;
  speed = 0;
  /** 0 = 面朝访客,正 = 朝屏幕右侧 */
  heading = 0.5;
  /** 头相对身体的偏航与俯仰(抬头为正) */
  yaw = 0;
  pitch = 0;
  readonly weights: Weights = { walk: 0, run: 0, sit: 1, curl: 0, crouch: 0, leap: 0, stretch: 0 };
  readonly phase: Weights = { walk: 0, run: 0, sit: 0, curl: 0, crouch: 0, leap: 0, stretch: 0 };
  /** 0 睁眼、1 闭眼 */
  lid = 0;
  private act: Act = "sit";
  private since = 0;
  private nextBlink = 2.4;

  /** `scale`:一个模型单位多少像素 */
  constructor(private scale: number) {}

  get asleep(): boolean {
    return this.act === "sleep";
  }

  /** 睡熟后画面静止,渲染循环可以停下。 */
  get still(): boolean {
    return this.act === "sleep" && this.since > STILL_AFTER;
  }

  get settled(): boolean {
    return this.act === "sit" && this.speed < 5;
  }

  /** 离开当前位置重新落座(换停靠方式、关闭引导后)。 */
  settle(at: Point, scale: number): void {
    this.x = at.x;
    this.y = at.y;
    this.scale = scale;
    this.speed = 0;
    this.enter("sit");
  }

  rouse(): void {
    if (this.act === "sleep") this.enter("stretch");
    else if (this.act === "sit") this.since = 0;
  }

  /** `target`:要跟随的位置,`null` 表示原地待着;`gaze`:眼睛看哪。 */
  update(dt: number, target: Point | null, gaze: Point | null): void {
    this.since += dt;
    const dx = target ? target.x - this.x : 0;
    const dz = target ? (target.y - this.y) / DEPTH : 0;
    const distance = Math.hypot(dx, dz);
    const bearing = Math.atan2(dx, dz);

    if (this.act === "sit") {
      if (distance > CHASE) this.enter(distance > CHASE * 1.6 ? "windup" : "go");
      else if (this.since > DROWSY) this.enter("sleep");
    } else if (this.act === "sleep") {
      if (distance > ASLEEP_CHASE) this.enter("stretch");
    } else if (this.act === "stretch") {
      if (this.since > 0.9) this.enter("sit");
    } else if (this.act === "windup") {
      if (this.since > WINDUP) this.enter("go");
    } else if (distance < REST + 4) this.enter("sit");

    this.move(dt, distance, bearing);
    this.regard(dt, gaze);
    this.express(dt);
  }

  private enter(act: Act): void {
    this.act = act;
    this.since = 0;
  }

  private move(dt: number, distance: number, bearing: number): void {
    const going = this.act === "go";
    let wanted = 0;
    if (going || this.act === "windup") {
      const error = wrap(bearing - this.heading);
      this.heading = wrap(this.heading + damp(0, error, 9, dt));
      // 没转过来之前不迈大步:否则会绕着目标打圈
      if (going) wanted = clamp((distance - REST) * 3.4, 46, RUN_SPEED) * clamp(0.12 + Math.cos(error), 0, 1);
    } else if (this.act === "sit") {
      // 坐着时转回来,让人看得见脸
      const facing = clamp(this.yaw + this.heading, -0.85, 0.85);
      this.heading = wrap(this.heading + damp(0, wrap(facing - this.heading), 2.2, dt));
    }
    this.speed = damp(this.speed, wanted, wanted > this.speed ? 6 : 12, dt);
    if (this.speed < 0.5) this.speed = 0;
    // 不越过停下的位置
    const step = Math.min(this.speed * dt, going ? Math.max(0, distance - REST) : Number.POSITIVE_INFINITY);
    this.x += Math.sin(this.heading) * step;
    this.y += Math.cos(this.heading) * step * DEPTH;
  }

  private regard(dt: number, gaze: Point | null): void {
    let yaw = 0;
    let pitch = 0;
    if (gaze && (this.act === "sit" || this.act === "go" || this.act === "windup")) {
      const dx = gaze.x - this.x;
      const dy = gaze.y - (this.y - this.scale * 0.55);
      // 指针浮在页面上方一点:它朝访客这一侧看过去
      yaw = clamp(wrap(Math.atan2(dx, 130 + Math.max(0, dy)) - this.heading), -1.1, 1.1);
      pitch = clamp(Math.atan2(-dy, 170 + Math.abs(dx) * 0.6), -0.55, 0.5);
    }
    this.yaw = damp(this.yaw, yaw, 8, dt);
    this.pitch = damp(this.pitch, pitch, 8, dt);
  }

  private express(dt: number): void {
    const { weights, phase, act, speed } = this;
    const moving = smoothstep(8, 60, speed);
    const gallop = smoothstep(WALK_SPEED, WALK_SPEED * 2.2, speed);
    const resting = 1 - moving;
    const target: Weights = {
      walk: moving * (1 - gallop),
      run: moving * gallop,
      sit: act === "sit" || act === "go" ? resting : 0,
      curl: act === "sleep" ? resting : 0,
      crouch: act === "windup" ? resting : 0,
      leap: 0,
      stretch: act === "stretch" ? resting : 0,
    };
    for (const name of Object.keys(target) as (keyof Weights)[]) weights[name] = damp(weights[name], target[name], act === "sleep" ? 3.5 : 12, dt);
    const units = speed / this.scale;
    phase.walk += Math.min(CADENCE, units / STRIDE_LENGTH.walk) * dt;
    phase.run += Math.min(CADENCE, units / STRIDE_LENGTH.run) * dt;
    phase.sit += dt / 3.7;

    this.nextBlink -= dt;
    if (this.nextBlink < -0.16) this.nextBlink = 2 + Math.random() * 4;
    const closed = act === "sleep" ? 1 : act === "stretch" ? 0.8 : this.nextBlink < 0 ? 1 : 0;
    this.lid = damp(this.lid, closed, act === "sleep" ? 3 : 32, dt);
  }
}
