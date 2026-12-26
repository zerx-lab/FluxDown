/**
 * 猫。有自己的作息:坐着发呆、舔毛、揣手、蜷着睡、醒来伸懒腰、换个地方待着;也回应访客:
 * - 红点:先盯,走近,伏低扭屁股,扑过去按住拍两下;扑过几次就腻了,歇一阵才会再上当。
 *   红点钻到家具或他脚下时,停在够得着的边上盯着,伸一次爪子,等它出来。
 * - 扔到地上的纸团:追过去扑,然后守着它。
 * - 光标在身上来回划是摸:眯眼、竖尾巴、打呼噜,摸久了翻肚皮;睡着时摸不会吵醒它。
 * - 点它:叫一声、慢慢眨眼,偶尔打个滚;睡着时会被叫醒。
 * 走路绕着家具和他的脚(见 path.ts);他转椅子把脚伸过来时,它会起身让开。
 */
import { AnimationMixer, Group, MathUtils, Mesh, MeshStandardMaterial, SkinnedMesh, Vector3, type AnimationAction, type Material, type Object3D } from "three";
import type { Model } from "./assets";
import { CatFace, FUR_BLACK } from "./cat-face";
import { CatRig, POSES, type Pose, type PoseName } from "./cat-rig";
import { CROWD, RUN, WALK, Walker, bodyGap, clearHeading, isClear, passable, refuge, runway, wrapAngle } from "./path";
import { lit, type Shared } from "./shading";
import { HAUNTS, groundAt, isFree } from "./space";

const SIZE = 0.58;
/** 扑到后前爪在身体前方多远 */
const REACH = 0.44 * SIZE;
/** 一次最远扑多远 */
const LEAP = 0.7;
/** 够不着猎物时停在离边缘多远:留出头的位置,才能正对着看 */
const WATCH = 0.14;
/** 原地转身时爪子离转轴多远:转身也要踏步 */
const PIVOT_ARM = 0.09;
/** 访客偏离正脸多少弧度以内只转头;再多就起身踏着步转过去 */
const SWIVEL = 0.5;
/** 暂停时停手后只再画两帧(见 Stage.invalidate):第三帧必须收起享受的样子,否则会一直打呼噜 */
const STILL_FRAMES = 3;
const LEAP_SECONDS = 0.42;
/** 连扑几次后腻味,以及歇多久 */
const PATIENCE = 3;
const BORED = 26;

type Act = "stand" | "sit" | "loaf" | "curl" | "groom" | "stretch" | "crouch" | "leap" | "pin" | "roll" | "walk";
/** 给界面用的状态,对应文案 `room.cat` */
export type CatDoing = "idle" | "wash" | "sleep" | "play" | "love" | "roam";
export type CatReply = "wake" | "meow" | "roll";

/** 这些时候脚伸过来会起身让开 */
const RESTING: Partial<Record<Act, true>> = { stand: true, sit: true, loaf: true, curl: true, groom: true, stretch: true, roll: true };

/** 每个动作持续的秒数范围 */
const SPAN: Record<Act, readonly [number, number]> = {
  stand: [1.2, 2.5],
  sit: [6, 13],
  loaf: [16, 30],
  curl: [30, 60],
  groom: [5, 8],
  stretch: [2.8, 2.8],
  crouch: [0.95, 0.95],
  leap: [LEAP_SECONDS, LEAP_SECONDS],
  pin: [1.7, 1.7],
  roll: [4.6, 4.6],
  walk: [20, 20],
};

const between = ([low, high]: readonly [number, number]) => low + Math.random() * (high - low);
const step = new Vector3();
const gaze = new Vector3();

export class Cat {
  readonly root = new Group();
  readonly body: readonly (readonly [Object3D, number])[];
  private readonly rig: CatRig;
  private readonly face: CatFace;
  private readonly mixer: AnimationMixer;
  private readonly walk: AnimationAction;
  private readonly run: AnimationAction;
  private readonly head: Object3D;
  private readonly walker = new Walker(HAUNTS[0][0], HAUNTS[0][1], 1.35);
  /** 会动的障碍(他的脚),由 `update` 传入 */
  private avoid: readonly Vector3[] = [];
  private act: Act = "sit";
  private since = 0;
  private until = 9;
  /** 走跑片段的权重,与平滑后的真实速度 */
  private stride = 0;
  private speed = 0;
  private clock = 0;

  /** 到了做什么;到了之后转身找朝向用了多久 */
  private then: Act = "sit";
  private pivot = 0;
  private facing = 0;
  /** 这一趟是在追猎物 / 在给他的脚让路 */
  private chasing = false;
  private yielding = false;
  /** 让过一次后,隔一会儿才会再让 */
  private settled = 0;
  /** 被摸停下来的:摸完接着坐下,不走开 */
  private soothed = false;

  /** 红点或纸团;`fetched` 表示是纸团 */
  private readonly quarry = new Vector3();
  private hasQuarry = false;
  private fetched = false;
  private interest = 0;
  private pounces = 0;
  private bored = 0;
  /** 放弃了的猎物:够不着只能看着,或走不过去;以及当时它在哪、还要多久才肯再试 */
  private spurned: "watched" | "stuck" | null = null;
  private readonly spurnedAt = new Vector3();
  private sulk = 0;
  private watching = false;
  private readonly leapFrom = new Vector3();
  private readonly leapTo = new Vector3();

  private stroke = 0;
  /** 上次被摸之后更新了几帧 */
  private untouched = 0;
  private still = false;
  private spoiled = 0;
  private spoiledRest = 0;
  private visitor: Vector3 | null = null;
  private greeted = 0;
  private meow = 0;
  private slowBlink = 0;
  private nextBlink = 3;
  private blink = 0;
  private nextGlance = 0;
  private readonly glance = new Vector3();
  private readonly look = { yaw: 0, pitch: 0 };
  private readonly twitch = { left: 0, right: 0, next: 4 };
  private flat = 0;
  /** 扑住时触发,供声音与纸张反应 */
  onPounce: ((at: Vector3) => void) | null = null;

  constructor(model: Model, shared: Shared) {
    const { scene, clips } = model;
    this.root.add(scene);
    this.root.updateMatrixWorld(true);
    scene.traverse((object) => {
      if (!(object instanceof SkinnedMesh)) return;
      const material = object.material as MeshStandardMaterial;
      material.roughness = 1;
      // 顶点色存的是花纹的有符号场:r = 白毛,g = 耳窝;在片元里取阈值,边界是平滑曲线
      lit(material, shared, {
        key: "fur",
        shade: [0.6, 0.62, 1],
        rim: 0.55,
        color: /* glsl */ `
          float white = smoothstep(0.5 - fwidth(vColor.r), 0.5 + fwidth(vColor.r), vColor.r);
          diffuseColor.rgb = mix(${FUR_BLACK}, vec3(0.82, 0.83, 0.9), white);
          diffuseColor.rgb = mix(diffuseColor.rgb, vec3(0.8, 0.36, 0.44), smoothstep(0.42, 0.58, vColor.g));
        `,
      });
      // 不接投影:大头会在自己胸口上压出一片网点
      object.castShadow = true;
      object.frustumCulled = false;
    });
    this.rig = new CatRig(scene);
    const bone = (name: string): Object3D => {
      const found = scene.getObjectByName(name);
      if (!found) throw new Error(`missing cat bone: ${name}`);
      return found;
    };
    this.head = bone("head");
    this.face = new CatFace(shared);
    scene.add(this.face.group);
    this.face.group.updateMatrixWorld(true);
    this.head.attach(this.face.group);
    this.body = [
      [bone("chest"), 0.1],
      [bone("hips"), 0.1],
      [this.head, 0.09],
    ];
    this.mixer = new AnimationMixer(scene);
    const action = (name: string): AnimationAction => {
      const clip = clips.find((c) => c.name === name);
      if (!clip) throw new Error(`missing cat clip: ${name}`);
      return this.mixer.clipAction(clip).play();
    };
    this.walk = action("walk");
    this.run = action("run");
    Object.assign(this.rig.now, POSES.sit);
    this.root.scale.setScalar(SIZE);
  }

  get position(): Vector3 {
    return this.walker.at;
  }

  get asleep(): boolean {
    return this.act === "curl";
  }

  get doing(): CatDoing {
    if (this.stroke > 0.3 || this.act === "roll") return "love";
    if (this.act === "curl") return "sleep";
    if (this.act === "groom") return "wash";
    if (this.act === "crouch" || this.act === "leap" || this.act === "pin" || (this.hasQuarry && (this.chasing || (this.watching && this.interest > 0.15)))) return "play";
    return this.act === "walk" ? "roam" : "idle";
  }

  // ── 访客的动作 ──

  /** 地板上的红点;离开地板时传 null。只有动起来的点才有意思。 */
  chase(point: Vector3 | null): void {
    if (this.fetched) return;
    if (!point) {
      this.hasQuarry = false;
      return;
    }
    // 放弃了的猎物再怎么晃也不添兴趣,否则会没完没了地盯着家具底下
    if (this.hasQuarry && this.bored <= 0 && !this.spurned) this.interest = Math.min(1.4, this.interest + Math.min(0.1, point.distanceTo(this.quarry) * 0.6));
    this.quarry.copy(point);
    this.hasQuarry = true;
  }

  /** 纸团落地:马上去追,哪怕刚才已经腻了。 */
  fetch(point: Vector3): void {
    if (this.act === "curl" || this.act === "roll" || !isFree(point.x, point.z, 0.05)) return;
    this.quarry.copy(point);
    this.hasQuarry = this.fetched = true;
    this.interest = 1.4;
    this.bored = 0;
    this.spurned = null;
  }

  /** 光标在它身上划了一下。走着的时候要连着摸几下才会停,见 `update`。 */
  pet(): void {
    this.stroke = Math.min(1, this.stroke + 0.12);
    this.untouched = 0;
  }

  greet(from: Vector3): CatReply {
    if (this.act === "curl") {
      this.enter("stretch");
      return "wake";
    }
    this.greeted += 1;
    // 暂停时时间不走,打滚会停不下来
    if (!this.still && this.greeted % 4 === 0 && (this.act === "sit" || this.act === "loaf" || this.act === "stand")) {
      this.enter("roll");
      return "roll";
    }
    this.meow = 1;
    this.slowBlink = 1;
    this.glance.copy(from);
    this.nextGlance = 4;
    return "meow";
  }

  /** 叫它过来。 */
  call(to: Vector3): void {
    this.meow = 1;
    this.go(to.x, to.z, "sit");
  }

  /** 有人蹲到它面前(传眼睛的位置)时不乱跑;离开时传 null。 */
  visit(from: Vector3 | null): void {
    this.visitor = from;
    if (from && this.act === "walk" && !this.yielding) this.settle("sit");
  }

  nap(): void {
    if (this.act === "sit" || this.act === "loaf") this.enter("curl");
  }

  // ── 行为 ──

  private enter(act: Act): void {
    this.act = act;
    this.since = 0;
    this.until = between(SPAN[act]);
    this.pivot = 0;
    this.watching = this.chasing = this.yielding = false;
    if (act !== "stand") this.soothed = false;
  }

  private go(x: number, z: number, then: Act): void {
    this.then = then;
    this.enter("walk");
    this.walker.head(x, z, this.avoid);
  }

  /** 就地停下来做 `then`;停稳前先转到放得下身体的朝向(见 `arrive`)。 */
  private settle(then: Act): void {
    this.walker.stop();
    this.then = then;
    this.chasing = this.yielding = false;
    if (this.act !== "walk") this.enter("walk");
  }

  /** 走不动了:原地坐下,别再惦记同一个目标。 */
  private giveUp(): void {
    if (this.chasing) {
      this.spurn("stuck");
      this.interest = 0;
      if (this.fetched) this.fetched = this.hasQuarry = false;
    }
    this.settled = 2;
    this.settle("sit");
  }

  private spurn(why: "watched" | "stuck"): void {
    this.spurned = why;
    this.spurnedAt.copy(this.quarry);
    this.sulk = why === "watched" ? 6 : 3;
    if (why === "watched") this.tire();
  }

  /** 扑空、白等都算一次,几次之后就腻了。 */
  private tire(): void {
    this.pounces += 1;
    if (!this.fetched && this.pounces < PATIENCE) return;
    this.pounces = 0;
    this.bored = BORED;
    this.interest = Math.min(this.interest, 0.5);
  }

  /** 当前动作做完了,接着做什么。 */
  private next(): void {
    const dice = Math.random();
    switch (this.act) {
      case "curl":
        this.enter("stretch");
        return;
      case "stretch":
      case "stand":
        if (this.soothed || this.visitor || dice < 0.35) this.enter("sit");
        else this.wander();
        return;
      case "walk":
        this.giveUp();
        return;
      case "sit":
        if (dice < 0.36) this.enter("groom");
        else if (dice < 0.6) this.enter("loaf");
        else if (this.visitor) this.enter(dice < 0.75 ? "stretch" : "sit");
        else this.wander();
        return;
      case "loaf":
        // 有人看着就不睡
        this.enter(this.visitor || dice < 0.4 ? "stretch" : "curl");
        return;
      case "leap":
        this.land();
        return;
      case "crouch":
        this.spring();
        return;
      default:
        this.enter("sit");
    }
  }

  private wander(): void {
    const { at } = this.walker;
    const spots = HAUNTS.filter(([x, z]) => Math.hypot(x - at.x, z - at.z) > 0.5 && isClear(x, z, this.avoid, 0.03));
    const [x, z] = spots[Math.floor(Math.random() * spots.length)];
    this.go(x, z, Math.random() < 0.4 ? "loaf" : "sit");
  }

  /** 猎物露在外面,爪子按得到;钻到家具或他的脚底下就不算。 */
  private exposed(): boolean {
    const { x, z } = this.quarry;
    if (!isFree(x, z, 0.05)) return false;
    for (const other of this.avoid) if (Math.hypot(x - other.x, z - other.z) < 0.2) return false;
    return true;
  }

  /** 算好落点:沿直线扑到前爪按住目标,路上有东西就短一截。返回前爪还差多远。 */
  private aim(): number {
    const { at } = this.walker;
    step.subVectors(this.quarry, at).setY(0);
    const distance = step.length();
    this.leapTo.copy(at);
    if (distance <= REACH) return 0;
    this.leapTo.addScaledVector(step, Math.min(LEAP, distance - REACH) / distance);
    this.leapTo.lerpVectors(at, this.leapTo, runway(at, this.leapTo, this.avoid, 0));
    return distance - REACH - Math.hypot(this.leapTo.x - at.x, this.leapTo.z - at.z);
  }

  private spring(): void {
    // 伏着的工夫它钻进去了:不扑,盯着
    if (!this.exposed()) {
      this.spurn("watched");
      this.settle("sit");
      return;
    }
    // 它绕到身后去了:不拧着身子横着扑
    const { at, heading } = this.walker;
    if (Math.abs(wrapAngle(Math.atan2(this.quarry.x - at.x, this.quarry.z - at.z) - heading)) > 0.9) {
      this.settle("sit");
      return;
    }
    this.aim();
    this.leapFrom.copy(this.walker.at);
    this.enter("leap");
  }

  private land(): void {
    this.enter("pin");
    this.onPounce?.(this.quarry);
    this.interest = 0.35;
    this.tire();
    if (this.fetched) {
      this.fetched = false;
      this.hasQuarry = false;
    }
  }

  /** 放弃过的猎物值不值得再理:它露出来了,或挪远了而且已经歇够。 */
  private tempted(): boolean {
    const out = this.spurned === "watched" && this.sulk < 4.5 && this.exposed();
    if (!out && (this.sulk > 0 || Math.hypot(this.quarry.x - this.spurnedAt.x, this.quarry.z - this.spurnedAt.z) < 0.4)) return false;
    this.spurned = null;
    if (out && this.watching && this.bored <= 0) this.interest = Math.max(this.interest, 0.7);
    return true;
  }

  private hunt(): void {
    const { act, quarry, walker } = this;
    if (!this.hasQuarry || this.yielding || act === "leap" || act === "pin" || act === "crouch" || act === "roll" || this.stroke > 0.3) return;
    if (this.spurned && !this.tempted()) return;
    if (this.interest < (act === "curl" ? 1.2 : 0.6)) return;
    const dx = quarry.x - walker.at.x;
    const dz = quarry.z - walker.at.z;
    if (Math.hypot(dx, dz) < 0.72 && Math.abs(wrapAngle(Math.atan2(dx, dz) - walker.heading)) < 0.45 && this.exposed() && this.aim() < 0.12) {
      this.enter("crouch");
      return;
    }
    // 已经在追才只改目标;刚停下或正原地转身时手里没有路,得重新出发
    if (act === "walk" && this.chasing && this.pivot === 0) walker.goal.set(quarry.x, 0, quarry.z);
    else this.go(quarry.x, quarry.z, "sit");
    this.chasing = true;
  }

  /** 歇着时他的脚伸到身边:起来换个宽敞的地方。 */
  private makeWay(): void {
    const { at, heading } = this.walker;
    if (this.settled > 0 || !RESTING[this.act] || bodyGap(at, heading, this.avoid) >= CROWD) return;
    this.settled = 1.5;
    const spot = refuge(at, this.avoid);
    if (!spot) return;
    this.go(spot.x, spot.z, "sit");
    this.yielding = true;
  }

  /** 走到了:够得着就伏下准备扑,它跑开了就跟过去,否则转到放得下身体的朝向再歇。 */
  private arrive(dt: number): void {
    const { walker, quarry } = this;
    const { at } = walker;
    if (this.chasing && this.hasQuarry && this.interest > 0.3 && !this.spurned) {
      if (this.exposed() && this.aim() < 0.2) {
        this.enter("crouch");
        return;
      }
      if (this.exposed() && walker.reroute(quarry.x, quarry.z, this.avoid)) {
        this.pivot = 0;
        return;
      }
      this.spurn("watched");
    }
    const watching = this.spurned === "watched" && this.hasQuarry && this.interest > 0.3;
    let want = walker.heading;
    // 猎物就在身子底下时方向没有意义,跟着转会打转
    if (watching) {
      if (Math.hypot(quarry.x - at.x, quarry.z - at.z) > 0.12) want = Math.atan2(quarry.x - at.x, quarry.z - at.z);
    } else if (this.visitor) want = Math.atan2(this.visitor.x - at.x, this.visitor.z - at.z) + 0.3;
    // 选定一个朝向就转过去:左右差不多远时每帧重选会来回摆
    if (this.pivot === 0) this.facing = clearHeading(at, want, walker.heading, this.avoid);
    this.pivot += dt;
    const left = walker.turn(this.facing, dt, 3.2);
    if (Math.abs(left) > 0.1 && this.pivot < 1.4) return;
    this.enter(this.then);
    this.watching = watching;
    if (watching && this.fetched) {
      // 纸团滚到够不着的地方:守着看一会儿就算了
      this.fetched = this.hasQuarry = false;
      this.interest = 0.35;
      this.glance.copy(quarry);
      this.nextGlance = 4;
    }
  }

  private move(dt: number): void {
    const { walker, avoid, quarry } = this;
    const { at } = walker;
    const distance = Math.hypot(quarry.x - at.x, quarry.z - at.z);
    if (this.act === "walk") {
      const hunting = this.chasing && this.hasQuarry && this.interest > 0.3;
      const run = this.chasing && (this.fetched || (hunting && distance > 1.1)) ? 1 : this.yielding ? 0.3 : 0;
      // 它钻到椅子或脚底下、又已经在跟前了:就地盯着,不绕着椅子两头跑
      if (hunting && (this.pivot > 0 || (distance < 1 && !this.exposed())) && isClear(at.x, at.z, avoid, 0)) {
        walker.coast(dt, avoid);
        this.arrive(dt);
        return;
      }
      const progress = walker.follow(dt, avoid, run, !hunting ? 0.04 : walker.exact ? REACH : WATCH);
      if (progress === "arrived") this.arrive(dt);
      else if (progress === "stuck") this.giveUp();
      else this.pivot = 0;
      return;
    }
    if (this.act === "leap") {
      step.lerpVectors(this.leapFrom, this.leapTo, Math.min(1, this.since / LEAP_SECONDS));
      // 半空中他的脚伸过来了:就地落下
      if (passable(at.x, at.z, step.x, step.z, avoid, 0)) at.set(step.x, 0, step.z);
      else {
        this.leapFrom.copy(at);
        this.leapTo.copy(at);
      }
      return;
    }
    walker.coast(dt, avoid);
    if (this.act === "crouch" || (this.act === "pin" && this.hasQuarry)) {
      // 伏着时只慢慢挪着瞄,跟着红点快转会像抽搐
      if (distance > 0.12) walker.turn(Math.atan2(quarry.x - at.x, quarry.z - at.z), dt, 1.8);
    }
    // 有人蹲在面前:偏得不多只转头(见 `regard`),偏多了才起身转过去坐下。正被摸着、正盯着猎物时不动
    else if (this.visitor && this.stroke < 0.3 && (this.act === "sit" || this.act === "loaf" || this.act === "stand") && !(this.watching && this.hasQuarry && this.interest > 0.15)) {
      const want = clearHeading(at, Math.atan2(this.visitor.x - at.x, this.visitor.z - at.z) + 0.3, walker.heading, avoid);
      if (Math.abs(wrapAngle(want - walker.heading)) > SWIVEL) this.settle("sit");
    }
  }

  // ── 姿势 ──

  private target(): Pose {
    const { act, since, clock } = this;
    const name: PoseName = act === "walk" ? "stand" : this.stroke > 0.35 && act === "stand" ? "rub" : act;
    const pose: Pose = { ...POSES[name] };
    pose.y += Math.sin(clock * (act === "curl" ? 1.3 : 2.1)) * (act === "curl" ? 0.006 : 0.0025);
    if (act === "groom") {
      const lick = Math.sin(since * 7);
      pose.nod += lick * 0.13;
      pose.fry += lick * 0.012;
    } else if (act === "sit" && this.watching) {
      // 够不着,伸一次爪子试试
      const paw = Math.sin(MathUtils.clamp((since - 1) / 1.1, 0, 1) * Math.PI);
      pose.fry += paw * 0.09;
      pose.frz += paw * 0.16;
    } else if (act === "crouch") {
      // 起跳前扭屁股
      const wiggle = Math.sin(since * 21) * MathUtils.smoothstep(since, 0.35, 0.55);
      pose.x += wiggle * 0.016;
      pose.roll += wiggle * 0.06;
      pose.wag = Math.sin(since * 9) * 0.7;
    } else if (act === "pin") {
      // 左右爪交替拍
      const beat = since * 7.5;
      const paw = Math.max(0, Math.sin(beat));
      if (Math.floor(beat / Math.PI / 2) % 2 === 0) {
        pose.fly += paw * 0.12;
        pose.flz += paw * 0.03;
      } else {
        pose.fry += paw * 0.12;
        pose.frz += paw * 0.03;
      }
    } else if (act === "roll") {
      const rock = Math.sin(since * 3.2);
      pose.roll += rock * 0.22;
      pose.fly += Math.sin(since * 5) * 0.03;
      pose.fry += Math.cos(since * 4.3) * 0.03;
      pose.rly += Math.cos(since * 3.7) * 0.025;
    } else if (act === "stretch") {
      // 先压前胸,再起身
      const hold = Math.sin(Math.min(1, since / 2.5) * Math.PI);
      for (const key of ["y", "z", "pitch", "flz", "frz", "kneel", "tail"] as const) pose[key] = MathUtils.lerp(POSES.stand[key], pose[key], Math.min(1, hold * 1.5));
    }
    if (this.stroke > 0.3 && act !== "roll" && act !== "stand") {
      pose.nod += 0.16 * this.stroke;
      pose.tilt += 0.18 * this.stroke;
    }
    return pose;
  }

  /** 眼睛、嘴、耳朵。 */
  private express(dt: number, still: boolean): void {
    const { uLid, uHappy, uPupil } = this.face.uniforms;
    if (!still) {
      this.nextBlink -= dt;
      if (this.nextBlink < 0) {
        this.blink = 1;
        this.nextBlink = 2.5 + Math.random() * 5;
      }
      this.twitch.next -= dt;
      if (this.twitch.next < 0) {
        this.twitch[Math.random() < 0.5 ? "left" : "right"] = 1;
        this.twitch.next = 2 + Math.random() * 7;
      }
    }
    this.blink = still ? 0 : Math.max(0, this.blink - dt * 5);
    this.slowBlink = Math.max(0, this.slowBlink - dt * 0.7);
    this.meow = Math.max(0, this.meow - dt * 1.9);
    this.twitch.left = still ? 0 : Math.max(0, this.twitch.left - dt * 5);
    this.twitch.right = still ? 0 : Math.max(0, this.twitch.right - dt * 5);
    const loved = this.stroke > 0.3 || this.act === "roll";
    const shut = loved || this.act === "curl" || this.act === "groom" || (this.act === "stretch" && this.since > 0.3 && this.since < 2) ? 1 : 0;
    const lid = Math.max(shut, Math.sin(this.blink * Math.PI), Math.sin(this.slowBlink * Math.PI) * 1.05);
    const keen = this.hasQuarry && this.interest > 0.3;
    const ease = still ? 1 : 1 - Math.exp(-dt * 14);
    uLid.value += (Math.min(1, lid) - uLid.value) * ease;
    uHappy.value += ((loved ? 1 : 0) - uHappy.value) * ease;
    // 暂停时动光标也会画几帧,瞳孔不跟着跳
    if (!still) uPupil.value += ((keen ? 0.68 : 0.47 + 0.04 * Math.sin(this.clock * 0.6)) - uPupil.value) * ease;
    const yawn = this.act === "stretch" ? Math.sin(MathUtils.clamp((this.since - 0.4) / 1.5, 0, 1) * Math.PI) : 0;
    this.face.open(Math.max(yawn, Math.sin(this.meow * Math.PI) * 0.8));
    this.flat += ((this.act === "crouch" || yawn > 0.3 ? 0.7 : loved ? 0.55 : 0) - this.flat) * ease;
  }

  /** 看向哪里:目标在身后就只看前方,头不会拧过去。暂停时不调用,头停在原处。 */
  private regard(dt: number, camera: Vector3): void {
    this.nextGlance -= dt;
    if (this.hasQuarry && (this.interest > 0.15 || this.act === "pin")) gaze.copy(this.quarry);
    else if (this.visitor) gaze.copy(this.visitor);
    else {
      if (this.nextGlance < 0) {
        // 时而看人,时而看别处
        if (Math.random() < 0.55) this.glance.copy(camera);
        else this.glance.set(this.walker.at.x + (Math.random() - 0.5) * 4, 0.2 + Math.random() * 1.2, this.walker.at.z + (Math.random() - 0.5) * 4);
        this.nextGlance = 3 + Math.random() * 5;
      }
      gaze.copy(this.glance);
    }
    this.head.getWorldPosition(step);
    gaze.sub(step);
    let yaw = wrapAngle(Math.atan2(gaze.x, gaze.z) - this.walker.heading);
    let pitch = Math.atan2(gaze.y, Math.hypot(gaze.x, gaze.z));
    if (Math.abs(yaw) > 1.9 || this.act === "groom" || this.act === "curl" || this.act === "roll" || this.act === "leap" || this.act === "stretch") yaw = pitch = 0;
    yaw = MathUtils.clamp(yaw, -1.15, 1.15);
    pitch = MathUtils.clamp(pitch, -0.5, 0.5);
    const ease = 1 - Math.exp(-dt * (this.hasQuarry ? 11 : 5));
    this.look.yaw += (yaw - this.look.yaw) * ease;
    this.look.pitch += (pitch - this.look.pitch) * ease;
    // 眼珠先到,头再跟上
    this.face.uniforms.uLook.value.set(MathUtils.clamp((yaw - this.look.yaw) * 0.4, -0.16, 0.16), MathUtils.clamp((pitch - this.look.pitch) * 0.4, -0.1, 0.1), 0);
  }

  /** `avoid`:会动的障碍(他的脚)。 */
  update(dt: number, camera: Vector3, still: boolean, avoid: readonly Vector3[]): void {
    const { walker } = this;
    const { at } = walker;
    this.avoid = avoid;
    this.still = still;
    this.stroke *= Math.exp(-dt * 0.9);
    this.untouched += 1;
    if (still) {
      this.speed = 0;
      if (this.untouched >= STILL_FRAMES) this.stroke = 0;
    } else {
      const { x, z } = at;
      const { heading } = walker;
      this.clock += dt;
      this.since += dt;
      this.bored = Math.max(0, this.bored - dt);
      this.interest = Math.max(0, this.interest - dt * (this.fetched ? 0 : 0.14));
      this.settled = Math.max(0, this.settled - dt);
      this.sulk = Math.max(0, this.sulk - dt);
      this.spoiledRest = Math.max(0, this.spoiledRest - dt);
      this.spoiled = this.stroke > 0.5 ? this.spoiled + dt : 0;
      if (this.spoiled > 2.6 && this.spoiledRest === 0 && (this.act === "sit" || this.act === "loaf" || this.act === "stand")) {
        this.spoiledRest = 20;
        this.enter("roll");
      }
      // 光标擦过不算,连着摸才停下来享受
      if (this.act === "walk" && this.stroke > 0.35 && !this.fetched && !this.yielding) {
        this.settle("stand");
        this.soothed = true;
      }
      this.makeWay();
      this.hunt();
      this.move(dt);
      if (dt > 0) {
        const moved = this.act === "leap" ? 0 : Math.max(Math.hypot(at.x - x, at.z - z), this.act === "walk" ? Math.abs(walker.heading - heading) * PIVOT_ARM : 0);
        this.speed += (moved / dt - this.speed) * (1 - Math.exp(-dt * 10));
      }
      // 正被摸着就不换动作
      if (this.since > this.until && !(this.stroke > 0.3 && (this.act === "sit" || this.act === "loaf" || this.act === "stand"))) this.next();
    }
    this.express(dt, still);
    if (!still) this.regard(dt, camera);

    const { root, rig } = this;
    const quick = this.act === "leap" ? 16 : this.act === "pin" ? 13 : this.act === "crouch" ? 9 : 5;
    rig.ease(this.target(), still ? 1 : 1 - Math.exp(-dt * quick));
    // 迈不迈步、走还是跑、步频,都只看身体真实的速度:脚底不打滑,停下就不踏步
    this.stride += (MathUtils.smoothstep(this.speed, 0.03, 0.18) - this.stride) * (still ? 1 : 1 - Math.exp(-dt * 12));
    const gallop = MathUtils.clamp((this.speed - WALK) / (RUN - WALK), 0, 1);
    const pace = Math.min(1, this.speed / WALK);
    this.walk.setEffectiveWeight(1 - gallop);
    this.run.setEffectiveWeight(gallop);
    this.walk.timeScale = 0.95 * pace;
    this.run.timeScale = 0.75 * pace;

    // 在模型坐标里摆好,再放到地板上
    root.position.set(0, 0, 0);
    root.rotation.y = 0;
    root.scale.setScalar(1);
    this.mixer.update(still ? 0 : dt);
    root.updateMatrixWorld(true);
    const clip = this.stride > 0.995 ? 1 : this.stride < 0.005 ? 0 : this.stride;
    rig.apply(clip, this.clock);
    const curled = rig.lean * (1 - clip);
    const rolled = Math.min(1, Math.abs(rig.now.roll) / 1.5) * (1 - clip);
    rig.face(this.look.yaw + curled, this.look.pitch, 1 - rolled * 0.75);
    rig.ear(this.flat, this.twitch.left, this.twitch.right);

    const hop = this.act === "leap" ? Math.sin(Math.min(1, this.since / LEAP_SECONDS) * Math.PI) * 0.17 : 0;
    const floor = groundAt(at.x, at.z);
    root.position.set(at.x, this.ground(floor, dt, still) + 0.006 + hop, at.z);
    root.rotation.y = walker.heading;
    root.scale.setScalar(SIZE);
    root.updateMatrixWorld(true);
  }

  private height = 0;
  private ground(floor: number, dt: number, still: boolean): number {
    this.height += (floor - this.height) * (still ? 1 : 1 - Math.exp(-dt * 12));
    return this.height;
  }

  dispose(): void {
    this.mixer.stopAllAction();
    this.root.traverse((object) => {
      if (!(object instanceof Mesh)) return;
      object.geometry.dispose();
      (object.material as Material).dispose();
    });
  }
}
