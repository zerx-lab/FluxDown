/** 骨骼修正:在动捕结果之上做世界空间旋转、两段反解与限幅注视。 */
import { MathUtils, Matrix4, Quaternion, Vector3, type Object3D } from "three";

const parentTurn = new Quaternion();
const swing = new Quaternion();
const identity = new Quaternion();
const a = new Vector3();
const b = new Vector3();
const c = new Vector3();
const u = new Vector3();
const v = new Vector3();
const axis = new Vector3();
const goal = new Vector3();
const hinge = new Vector3();
const local = new Quaternion();
const facing = new Quaternion();
const basis = new Matrix4();

/** 绕世界坐标系旋转一根骨头,并刷新它以下的矩阵。 */
export function rotateWorld(bone: Object3D, turn: Quaternion): void {
  if (!bone.parent) return;
  bone.parent.getWorldQuaternion(parentTurn);
  bone.quaternion.premultiply(parentTurn).premultiply(turn).premultiply(parentTurn.invert());
  bone.updateWorldMatrix(false, true);
}

/** 让 `end` 够到 `target`:先按余弦定理定肘角,再整臂对准。肘部朝向沿用动捕。 */
export function reach(upper: Object3D, lower: Object3D, end: Object3D, target: Vector3, weight: number): void {
  if (weight <= 0.001) return;
  upper.getWorldPosition(a);
  lower.getWorldPosition(b);
  end.getWorldPosition(c);
  goal.copy(c).lerp(target, weight);
  const ab = a.distanceTo(b);
  const bc = b.distanceTo(c);
  const d = MathUtils.clamp(a.distanceTo(goal), Math.abs(ab - bc) + 1e-3, ab + bc - 1e-3);
  u.subVectors(a, b).normalize();
  v.subVectors(c, b).normalize();
  const now = Math.acos(MathUtils.clamp(u.dot(v), -1, 1));
  const want = Math.acos(MathUtils.clamp((ab * ab + bc * bc - d * d) / (2 * ab * bc), -1, 1));
  axis.crossVectors(u, v);
  if (axis.lengthSq() > 1e-8) rotateWorld(lower, swing.setFromAxisAngle(axis.normalize(), want - now));
  end.getWorldPosition(c);
  u.subVectors(c, a).normalize();
  v.subVectors(goal, a).normalize();
  rotateWorld(upper, swing.setFromUnitVectors(u, v));
}

/** 骨头指向 `dir`、关节轴对准 `hinge`;`front` 是初始姿势里关节凸出的方向(骨头本地坐标)。 */
function place(bone: Object3D, child: Object3D, front: Vector3, dir: Vector3, weight: number): void {
  u.copy(child.position).normalize();
  axis.crossVectors(u, front).normalize();
  local.setFromRotationMatrix(basis.makeBasis(u, axis, v.crossVectors(u, axis)));
  facing.setFromRotationMatrix(basis.makeBasis(dir, hinge, v.crossVectors(dir, hinge)));
  orient(bone, facing.multiply(local.invert()), weight);
}

/**
 * 两段反解,膝或肘朝 `pole`(世界方向)凸出。
 * 朝向只由根部位置、目标与 pole 决定,不读动捕当前的弯曲:腿快伸直时那根弯曲轴会乱跳。
 */
export function bend(upper: Object3D, lower: Object3D, end: Object3D, front: Vector3, target: Vector3, pole: Vector3, weight: number): void {
  if (weight <= 0.001) return;
  const ab = lower.position.length();
  const bc = end.position.length();
  goal.copy(target).sub(upper.getWorldPosition(a));
  // 不许完全伸直:留一点弯才像活人,也避开奇点
  const d = MathUtils.clamp(goal.length(), Math.abs(ab - bc) + 1e-3, (ab + bc) * 0.97);
  goal.normalize();
  b.copy(pole).addScaledVector(goal, -pole.dot(goal)).normalize();
  hinge.crossVectors(goal, b);
  const along = (ab * ab - bc * bc + d * d) / (2 * d);
  b.multiplyScalar(Math.sqrt(Math.max(0, ab * ab - along * along))).addScaledVector(goal, along);
  c.copy(goal).multiplyScalar(d).sub(b).normalize();
  place(upper, lower, front, b.normalize(), weight);
  place(lower, end, front, c, weight);
}

/** 手要转到 `world` 时,前臂先分担 `share` 的扭转:全压在手腕上,袖口会拧成麻花。 */
export function roll(lower: Object3D, end: Object3D, world: Quaternion, share: number): void {
  lower.getWorldQuaternion(local).invert().multiply(world);
  u.copy(end.position).normalize();
  const twist = 2 * Math.atan2((local.x * u.x + local.y * u.y + local.z * u.z) * (local.w < 0 ? -1 : 1), Math.abs(local.w));
  lower.quaternion.multiply(swing.setFromAxisAngle(u, twist * share));
  lower.updateWorldMatrix(false, true);
}

/** 把骨头的「正前方」转向世界方向 `toward`(单位向量),最多转 `limit` 弧度。 */
export function aim(bone: Object3D, forward: Vector3, toward: Vector3, limit: number, weight: number): void {
  if (weight <= 0.001) return;
  bone.getWorldQuaternion(parentTurn);
  u.copy(forward).applyQuaternion(parentTurn).normalize();
  swing.setFromUnitVectors(u, toward);
  const angle = 2 * Math.acos(MathUtils.clamp(Math.abs(swing.w), 0, 1));
  if (angle > limit) swing.slerp(identity, 1 - limit / angle);
  if (weight < 1) swing.slerp(identity, 1 - weight);
  rotateWorld(bone, swing);
}

/** 把骨头转到给定的世界朝向,按权重与动捕结果混合。 */
export function orient(bone: Object3D, world: Quaternion, weight: number): void {
  if (weight <= 0.001 || !bone.parent) return;
  bone.parent.getWorldQuaternion(parentTurn).invert();
  bone.quaternion.slerp(swing.copy(parentTurn).multiply(world), weight);
  bone.updateWorldMatrix(false, true);
}

/**
 * 手掌的世界朝向:`fingers` 是四指伸出的方向,`palm` 是掌心朝向(只取与手指垂直的分量)。
 * 骨架的初始姿势是双臂平举、掌心向下,左手指向 -x、右手指向 +x。
 */
export function palmFacing(side: "L" | "R", fingers: Vector3, palm: Vector3, out: Quaternion): Quaternion {
  u.copy(fingers).normalize();
  v.copy(palm).negate().addScaledVector(u, u.dot(palm)).normalize();
  axis.crossVectors(u, v);
  out.setFromRotationMatrix(basis.makeBasis(u, v, axis));
  return side === "L" ? out.multiply(swing.set(0, -1, 0, 0)) : out;
}

/** 世界方向在骨头本地坐标里的表示。 */
export function localDirection(bone: Object3D, direction: Vector3): Vector3 {
  return direction.clone().applyQuaternion(bone.getWorldQuaternion(new Quaternion()).invert());
}
