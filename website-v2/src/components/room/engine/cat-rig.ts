/**
 * 猫的姿势:一组数字描述骨盆、脊柱、四只爪子和尾巴,腿由反解补齐。
 * 走和跑用动作片段,其余全部在这里摆;头最后单独定向,始终端正,不随身体歪。
 * 数值都在模型坐标里:站立时肩高 0.35,头朝 +z,左边是 +x。
 */
import { Euler, MathUtils, Quaternion, Vector3, type Object3D } from "three";
import { orient, reach, rotateWorld } from "./bones";

export interface Pose {
  /** 骨盆:升降、前后、左右、抬头为正的俯仰、侧滚 */
  y: number;
  z: number;
  x: number;
  pitch: number;
  roll: number;
  /** 脊柱:抬胸为正、向左弯为正 */
  spine: number;
  bend: number;
  neck: number;
  /** 前爪:左右各 [x, y, z] */
  flx: number;
  fly: number;
  flz: number;
  frx: number;
  fry: number;
  frz: number;
  /** 后爪:左右各 [x, y, z] */
  rlx: number;
  rly: number;
  rlz: number;
  rrx: number;
  rry: number;
  rrz: number;
  /** 0 = 爪子踩在地上,1 = 跟着身体走(打滚、跳跃) */
  air: number;
  /** 前臂、后脚跟贴地的程度 */
  kneel: number;
  flat: number;
  /** 尾巴:抬起、末端卷曲、向左摆 */
  tail: number;
  curl: number;
  wag: number;
  /** 头:额外的俯仰、歪头 */
  nod: number;
  tilt: number;
}

export const STAND: Pose = {
  y: 0, z: 0, x: 0, pitch: 0, roll: 0, spine: 0, bend: 0, neck: 0,
  flx: 0.053, fly: 0.038, flz: 0.33, frx: -0.058, fry: 0.038, frz: 0.33,
  rlx: 0.076, rly: 0.038, rlz: -0.1, rrx: -0.084, rry: 0.038, rrz: -0.1,
  air: 0, kneel: 0, flat: 0, tail: 0.5, curl: 0.35, wag: 0, nod: 0, tilt: 0,
};
const pose = (change: Partial<Pose>): Pose => ({ ...STAND, ...change });

const SIT = pose({ y: -0.215, z: -0.02, pitch: 0.52, spine: 0.16, neck: -0.2, flx: 0.042, flz: 0.3, frx: -0.044, frz: 0.3, rlx: 0.1, rlz: 0.085, rrx: -0.1, rrz: 0.085, flat: 1, tail: -0.62, curl: -0.1, wag: 1.5 });
export const POSES = {
  stand: STAND,
  sit: SIT,
  loaf: pose({ y: -0.235, spine: 0.06, neck: -0.05, flx: 0.05, fly: 0.026, flz: 0.37, frx: -0.05, fry: 0.026, frz: 0.37, rlx: 0.105, rlz: 0.03, rrx: -0.105, rrz: 0.03, kneel: 1, flat: 1, tail: -0.5, curl: -0.08, wag: 2.5 }),
  curl: pose({ y: -0.245, roll: 0.16, spine: -0.15, bend: 2.5, neck: 0.5, flx: 0.16, fly: 0.026, flz: 0.24, frx: 0.08, fry: 0.026, frz: 0.3, rlx: 0.14, rlz: 0.05, rrx: -0.03, rrz: 0.08, kneel: 1, flat: 1, tail: -0.42, curl: -0.08, wag: 2.9, nod: -0.55, tilt: 0.2 }),
  /** 舔爪:坐着抬起右前爪,低头去够 */
  groom: { ...SIT, neck: 0.1, frx: -0.012, fry: 0.33, frz: 0.44, nod: -0.5, tilt: -0.16 },
  /** 伸懒腰:前胸压低、前爪伸远、屁股撅高 */
  stretch: pose({ y: 0.02, z: -0.09, pitch: -0.5, spine: 0.12, neck: -0.15, flx: 0.06, fly: 0.026, flz: 0.46, frx: -0.06, fry: 0.026, frz: 0.46, rlz: -0.15, rrz: -0.15, kneel: 1, tail: 1.25, curl: 0.5, nod: 0.2 }),
  /** 潜伏:贴地、屁股略高 */
  crouch: pose({ y: -0.13, pitch: -0.13, neck: 0.35, flx: 0.07, flz: 0.4, frx: -0.07, frz: 0.32, rlx: 0.09, rlz: -0.02, rrx: -0.09, rrz: -0.05, flat: 0.6, tail: -0.1, curl: 0.1 }),
  /** 腾空 */
  leap: pose({ pitch: 0.12, spine: 0.15, neck: 0.1, flx: 0.05, fly: 0.24, flz: 0.56, frx: -0.05, fry: 0.2, frz: 0.54, rlx: 0.07, rly: 0.13, rlz: -0.3, rrx: -0.07, rry: 0.1, rrz: -0.28, air: 1, tail: 0.5, curl: 0.1 }),
  /** 扑住:前爪按着光点 */
  pin: pose({ y: -0.09, pitch: -0.16, neck: 0.3, flx: 0.05, fly: 0.03, flz: 0.44, frx: -0.05, fry: 0.03, frz: 0.44, rlx: 0.085, rrx: -0.085, tail: 0.75, curl: 0.2, nod: -0.1 }),
  /** 翻肚皮 */
  roll: pose({ y: -0.255, x: -0.03, roll: 2.45, spine: -0.35, bend: 0.25, neck: 0.1, flx: 0.05, fly: 0.13, flz: 0.42, frx: -0.05, fry: 0.17, frz: 0.4, rlx: 0.11, rly: 0.13, rlz: 0, rrx: -0.11, rry: 0.16, rrz: -0.02, air: 1, tail: -0.2, curl: 0.2, wag: 0.5, tilt: 0.75 }),
  /** 被摸:站着弓背、尾巴竖直 */
  rub: pose({ y: 0.01, pitch: -0.03, spine: 0.1, neck: -0.12, tail: 1.35, curl: -0.12, nod: 0.24, tilt: 0.24 }),
} satisfies Record<string, Pose>;
export type PoseName = keyof typeof POSES;
const NECK = 0.74;
/** 侧弯里由骨盆反向承担的比例 */
const HIPS = 0.42;
const KEYS = Object.keys(STAND) as (keyof Pose)[];

const X = new Vector3(1, 0, 0);
const Y = new Vector3(0, 1, 0);
const Z = new Vector3(0, 0, 1);
const target = new Vector3();
const joint = new Vector3();
const from = new Vector3();
const to = new Vector3();
const axis = new Vector3();
const turn = new Quaternion();
const extra = new Quaternion();
const euler = new Euler(0, 0, 0, "YXZ");

interface Leg {
  upper: Object3D;
  lower: Object3D;
  ankle: Object3D;
  foot: Object3D;
  level: Quaternion;
}

export class CatRig {
  /** 当前姿势,缓动追向目标 */
  readonly now: Pose = { ...STAND };
  private readonly bones: { bone: Object3D; at: Vector3; turn: Quaternion; clipAt: Vector3; clipTurn: Quaternion }[] = [];
  private readonly root: Object3D;
  private readonly rootRest = new Quaternion();
  private readonly spine: Object3D[];
  private readonly neck: Object3D;
  private readonly head: Object3D;
  private readonly headRest = new Quaternion();
  private readonly ears: readonly [Object3D, Object3D];
  private readonly tail: Object3D[];
  private readonly legs: Record<"fl" | "fr" | "rl" | "rr", Leg>;

  constructor(scene: Object3D) {
    scene.updateMatrixWorld(true);
    const bone = (name: string): Object3D => {
      // GLTFLoader 会去掉名字里的点
      const found = scene.getObjectByName(name) ?? scene.getObjectByName(name.replace(".", ""));
      if (!found) throw new Error(`missing cat bone: ${name}`);
      return found;
    };
    this.root = bone("root");
    this.root.traverse((object) => {
      this.bones.push({ bone: object, at: object.position.clone(), turn: object.quaternion.clone(), clipAt: new Vector3(), clipTurn: new Quaternion() });
    });
    this.root.getWorldQuaternion(this.rootRest);
    this.spine = ["spine2", "spine_03", "spine_04", "chest"].map(bone);
    this.neck = bone("neck2");
    this.head = bone("head");
    this.head.getWorldQuaternion(this.headRest);
    this.ears = [bone("ear.L_01"), bone("ear.R_01")];
    this.tail = ["tail1", "tail2", "tail3", "tail4"].map(bone);
    const leg = (side: "L" | "R", end: "front" | "rear"): Leg => {
      const foot = bone(`${end}Foot.${side}`);
      return { upper: bone(`${end}Upr.${side}`), lower: bone(`${end}Lwr.${side}`), ankle: bone(`${end}Horselink.${side}`), foot, level: foot.getWorldQuaternion(new Quaternion()) };
    };
    this.legs = { fl: leg("L", "front"), fr: leg("R", "front"), rl: leg("L", "rear"), rr: leg("R", "rear") };
  }

  ease(goal: Pose, amount: number): void {
    for (const key of KEYS) this.now[key] += (goal[key] - this.now[key]) * amount;
  }

  /** 侧弯之后胸口朝向相对原来转过的角度 */
  get lean(): number {
    return this.now.bend * (1 - HIPS);
  }

  private bend(bone: Object3D, about: Vector3, angle: number): void {
    if (Math.abs(angle) > 1e-4) rotateWorld(bone, turn.setFromAxisAngle(about, angle));
  }

  /**
   * 摆姿势。调用时整只猫须处于模型坐标(位置归零、朝 +z)。
   * `clip`:走跑片段的权重,片段结果此刻已写在骨头上。
   */
  apply(clip: number, time: number): void {
    const { now, root } = this;
    if (clip > 0.001) {
      for (const entry of this.bones) {
        entry.clipAt.copy(entry.bone.position);
        entry.clipTurn.copy(entry.bone.quaternion);
      }
    }
    if (clip < 0.999) {
      for (const { bone, at, turn: rest } of this.bones) {
        bone.position.copy(at);
        bone.quaternion.copy(rest);
      }
      root.updateWorldMatrix(true, true);
      // 骨盆
      root.getWorldPosition(target);
      target.x += now.x;
      target.y += now.y;
      target.z += now.z;
      if (root.parent) root.parent.worldToLocal(target);
      root.position.copy(target);
      root.updateWorldMatrix(false, true);
      // 侧弯时骨盆往反方向让,整只猫卷成一圈而不是只扭脖子
      this.bend(root, Y, -now.bend * HIPS);
      this.bend(root, X, -now.pitch);
      this.bend(root, Z, now.roll);
      root.getWorldQuaternion(extra).multiply(turn.copy(this.rootRest).invert());
      const body = extra.clone();
      for (const part of this.spine) {
        this.bend(part, axis.copy(X).applyQuaternion(body), -now.spine / 4);
        this.bend(part, axis.copy(Y).applyQuaternion(now.roll > 1 ? body : extra.identity()), now.bend / 4);
      }
      this.bend(this.neck, axis.copy(X).applyQuaternion(turn.setFromAxisAngle(Y, this.lean)), now.neck);
      this.leg(this.legs.fl, now.flx, now.fly, now.flz, body, now.kneel, false);
      this.leg(this.legs.fr, now.frx, now.fry, now.frz, body, now.kneel, false);
      this.leg(this.legs.rl, now.rlx, now.rly, now.rlz, body, now.flat, true);
      this.leg(this.legs.rr, now.rrx, now.rry, now.rrz, body, now.flat, true);
      this.swish(body, time);
    }
    if (clip > 0.001 && clip < 0.999) {
      for (const { bone, clipAt, clipTurn } of this.bones) {
        bone.position.lerp(clipAt, clip);
        bone.quaternion.slerp(clipTurn, clip);
      }
    }
    // 骨架是真猫的长脖子,配大头要收短
    this.neck.position.multiplyScalar(NECK);
    root.updateWorldMatrix(true, true);
  }

  private leg({ upper, lower, ankle, foot, level }: Leg, x: number, y: number, z: number, body: Quaternion, flat: number, rear: boolean): void {
    const { air } = this.now;
    target.set(x, y, z);
    if (air > 0.001) {
      // 跟着身体:以骨盆为轴一起转
      this.root.getWorldPosition(joint);
      from.set(x, y - 0.37, z + 0.076).applyQuaternion(body).add(joint);
      target.lerp(from, air);
    }
    // 脚跟 / 手腕相对脚掌的位置:站着时在上方,贴地时在后方
    if (rear) joint.set(0, MathUtils.lerp(0.082, 0.004, flat), MathUtils.lerp(-0.03, -0.087, flat));
    else joint.set(0, MathUtils.lerp(0.047, 0.004, flat), MathUtils.lerp(-0.012, -0.047, flat));
    if (air > 0.001) joint.lerp(from.copy(joint).applyQuaternion(body), air);
    joint.add(target);
    reach(upper, lower, ankle, joint, 1);
    ankle.getWorldPosition(from);
    foot.getWorldPosition(to).sub(from).normalize();
    axis.subVectors(target, from).normalize();
    rotateWorld(ankle, turn.setFromUnitVectors(to, axis));
    extra.copy(level);
    if (air > 0.001) extra.slerp(turn.copy(body).multiply(level), air);
    orient(foot, extra, 1);
  }

  private swish(body: Quaternion, time: number): void {
    const { tail, curl, wag } = this.now;
    this.tail.forEach((part, i) => {
      // 摆动从根部传到末梢
      const wave = Math.sin(time * 1.7 - i * 0.9) * 0.1 * (i + 1) * 0.6;
      const lift = i === 0 ? tail - 0.55 : curl;
      this.bend(part, axis.copy(X).applyQuaternion(body), lift);
      this.bend(part, Y, -(wag / 4 + wave));
    });
  }

  /** 头的朝向:相对身体正前方的偏航与俯仰(抬头为正)。 */
  face(yaw: number, pitch: number, weight: number): void {
    const { nod, tilt } = this.now;
    this.bend(this.neck, Y, yaw * 0.35 * weight);
    euler.set(-(pitch + nod), yaw, tilt);
    orient(this.head, extra.setFromEuler(euler).multiply(this.headRest), weight);
  }

  /** 耳朵:`flat` 向两侧压平,`left` / `right` 是各自的抖动。 */
  ear(flat: number, left: number, right: number): void {
    this.head.getWorldQuaternion(extra).multiply(turn.copy(this.headRest).invert());
    axis.copy(Z).applyQuaternion(extra);
    this.bend(this.ears[0], axis, -flat * 0.5 - left * 0.25);
    this.bend(this.ears[1], axis, flat * 0.5 + right * 0.25);
  }
}
