/**
 * 把房间里的猫(src/components/room/assets/cat.glb)烘焙成首页粒子猫的数据:
 *
 *   bun scripts/bake-cat-particles.ts
 *
 * - 粒子:在网格表面取候选点,再用最远点采样挑出均匀的一组;取用前 k 颗仍然均匀,低配设备直接取前缀。
 * - 动作:走、跑片段与 `CatRig` 的姿势逐帧求骨骼矩阵,首页不需要 three.js 与反解。
 *
 * 改了 `cat.glb`、`cat-rig.ts` 或五官位置后重新运行。布局见 `cat-format.ts`。
 */
import { readFile, writeFile } from "node:fs/promises";
import { AnimationMixer, Euler, Matrix4, Quaternion, SkinnedMesh, Vector3, type Object3D } from "three";
import { MeshoptDecoder } from "three/examples/jsm/libs/meshopt_decoder.module.js";
import { GLTFLoader } from "three/examples/jsm/loaders/GLTFLoader.js";
import { CLIPS, FIXED, FRAMES, HEADER, KIND, STRIDE, type ClipName } from "../src/components/home/companion/cat-format";
import { CatRig, POSES } from "../src/components/room/engine/cat-rig";

const BODY = 5000;
const CANDIDATES = 40000;
/** 头部加密:五官要在一百来像素高的猫身上看得清 */
const HEAD_DENSITY = 1.35;

const root = new URL("../src/components/", import.meta.url);

// 固定种子:重复烘焙得到相同文件
let state = 0x9e3779b9;
const random = (): number => {
  state = (state + 0x6d2b79f5) | 0;
  let t = Math.imul(state ^ (state >>> 15), 1 | state);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};

interface Particle {
  at: Vector3;
  normal: Vector3;
  joints: [number, number];
  weight: number;
  white: number;
  kind: number;
  head: number;
  aux: number;
}

const file = await readFile(new URL("room/assets/cat.glb", root));
const { scene, animations } = await new GLTFLoader().setMeshoptDecoder(MeshoptDecoder).parseAsync(new Uint8Array(file).buffer, "");
scene.updateMatrixWorld(true);
const meshes: SkinnedMesh[] = [];
scene.traverse((object) => {
  if (object instanceof SkinnedMesh) meshes.push(object);
});
const [mesh] = meshes;
if (!mesh || meshes.length !== 1) throw new Error("cat.glb must contain exactly one skinned mesh");
const { bones, boneInverses } = mesh.skeleton;
const headBone = scene.getObjectByName("head");
if (!headBone) throw new Error("missing cat bone: head");
const under = (bone: Object3D | null): boolean => bone !== null && (bone === headBone || under(bone.parent));
const isHead = bones.map((bone) => under(bone));
const headJoint = bones.findIndex((bone) => bone === headBone);

// ── 粒子 ──

const { position, normal, color, skinIndex, skinWeight } = mesh.geometry.attributes;
const { index } = mesh.geometry;
if (!index) throw new Error("cat mesh is not indexed");
const triangles = index.array;

const corner = (attribute: typeof position, vertex: number) => new Vector3().fromBufferAttribute(attribute, vertex);
const areas = new Float64Array(triangles.length / 3);
let total = 0;
for (let t = 0; t < areas.length; t++) {
  const [a, b, c] = [0, 1, 2].map((k) => corner(position, triangles[t * 3 + k]).applyMatrix4(mesh.bindMatrix));
  total += b.sub(a).cross(c.sub(a)).length();
  areas[t] = total;
}

function surface(): Particle {
  const pick = random() * total;
  let low = 0;
  let high = areas.length - 1;
  while (low < high) {
    const mid = (low + high) >> 1;
    if (areas[mid] < pick) low = mid + 1;
    else high = mid;
  }
  const r = Math.sqrt(random());
  const s = random();
  const mix = [1 - r, r * (1 - s), r * s];
  const at = new Vector3();
  const facing = new Vector3();
  const influence = new Map<number, number>();
  let white = 0;
  let ear = 0;
  mix.forEach((share, k) => {
    const vertex = triangles[low * 3 + k];
    at.addScaledVector(corner(position, vertex), share);
    facing.addScaledVector(corner(normal, vertex), share);
    white += color.getX(vertex) * share;
    ear += color.getY(vertex) * share;
    for (let j = 0; j < 4; j++) {
      const joint = skinIndex.getComponent(vertex, j);
      influence.set(joint, (influence.get(joint) ?? 0) + skinWeight.getComponent(vertex, j) * share);
    }
  });
  const ranked = [...influence].sort((a, b) => b[1] - a[1]);
  const [first, second = [first[0], 0]] = ranked;
  let head = 0;
  let sum = 0;
  for (const [joint, weight] of ranked) {
    sum += weight;
    if (isHead[joint]) head += weight;
  }
  return {
    at: at.applyMatrix4(mesh.bindMatrix),
    normal: facing.transformDirection(mesh.bindMatrix),
    joints: [first[0], second[0]],
    weight: first[1] / (first[1] + second[1]),
    white: Math.min(1, Math.max(0, (white - 0.4) / 0.2)),
    kind: ear > 0.5 ? KIND.ear : KIND.fur,
    head: head / sum,
    aux: 0,
  };
}

/** 眼睛、鼻子、胡须:位置与尺寸取自 room/engine/cat-face.ts */
const HEAD_AT = new Vector3(0, 0.55, 0.425);
const GROW = 1.3;
const EYE_AT = new Vector3(0.0428, 0.0055, 0.0715);
const EYE_SIZE = new Vector3(0.0275, 0.03, 0.0105);
const place = (local: Vector3) => local.multiplyScalar(GROW).add(HEAD_AT);
// 五官坐标写在骨架的初始姿势里,粒子要存成蒙皮的绑定姿势
const toBind = new Matrix4().multiplyMatrices(headBone.matrixWorld, boneInverses[headJoint]).invert();
const onHead = (at: Vector3, facing: Vector3, kind: number, aux = 0): Particle => ({
  at: at.applyMatrix4(toBind),
  normal: facing.transformDirection(toBind),
  joints: [headJoint, headJoint],
  weight: 1,
  white: 1,
  kind,
  head: 1,
  aux,
});

const face: Particle[] = [];
for (const side of [-1, 1]) {
  const turn = new Quaternion().setFromEuler(new Euler(-0.06, side * 0.45, side * 0.07));
  const eye = (u: number, v: number, kind: number) => {
    const bulge = Math.sqrt(Math.max(0, 1 - u * u - v * v));
    const local = new Vector3(u * EYE_SIZE.x, v * EYE_SIZE.y, bulge * EYE_SIZE.z + 0.002).applyQuaternion(turn).add(new Vector3(side * EYE_AT.x, EYE_AT.y, EYE_AT.z));
    face.push(onHead(place(local), new Vector3(u * 0.4, v * 0.4, 1).applyQuaternion(turn), kind, (v + 1) / 2));
  };
  // 虹膜是一圈圈点,中间留出竖瞳
  for (let ring = 0; ring < 5; ring++) {
    const radius = 0.94 - ring * 0.15;
    const count = Math.round(34 * radius);
    for (let i = 0; i < count; i++) {
      const angle = ((i + ring * 0.5) / count) * Math.PI * 2;
      const u = Math.cos(angle) * radius;
      const v = Math.sin(angle) * radius;
      eye(u, v, Math.hypot(u / 0.34, v / 0.72) > 1 ? KIND.iris : KIND.pupil);
    }
  }
  for (let i = 0; i < 26; i++) {
    const angle = i * 2.4;
    const radius = Math.sqrt((i + 0.5) / 26);
    eye(Math.cos(angle) * radius * 0.28, Math.sin(angle) * radius * 0.64, KIND.pupil);
  }
  for (const [u, v] of [[0.24, 0.36], [0.31, 0.3], [0.2, 0.27], [0.28, 0.42]]) eye(u, v, KIND.glint);
  for (const [y, up] of [[0.006, 0.014], [0, 0], [-0.006, -0.013]]) {
    for (let i = 0; i < 16; i++) {
      const t = i / 15;
      const at = new Vector3(side * (0.034 + 0.078 * t), -0.029 + y + up * t * t, 0.08 - 0.018 * t * t);
      face.push(onHead(place(at), new Vector3(side * 0.5, 0.2, 1), KIND.whisker, t));
    }
  }
}
for (let i = 0; i < 16; i++) {
  const angle = i * 2.4;
  const radius = Math.sqrt(i / 16);
  face.push(onHead(place(new Vector3(Math.cos(angle) * radius * 0.008, -0.0165 + Math.sin(angle) * radius * 0.0055, 0.092)), new Vector3(0, 0, 1), KIND.nose));
}

// 眼睛底下不留毛:否则会从虹膜的缝里透出来
const fromBind = toBind.clone().invert();
const underEye = ({ at, head }: Particle): boolean => {
  if (head < 0.5) return false;
  const local = at.clone().applyMatrix4(fromBind).sub(HEAD_AT).divideScalar(GROW);
  return local.z > 0.03 && Math.hypot((Math.abs(local.x) - EYE_AT.x) / EYE_SIZE.x, (local.y - EYE_AT.y) / EYE_SIZE.y) < 0.98;
};
const candidates: Particle[] = [];
while (candidates.length < CANDIDATES) {
  const candidate = surface();
  if (!underEye(candidate)) candidates.push(candidate);
}
const nearest = new Float64Array(CANDIDATES).fill(Number.POSITIVE_INFINITY);
const body: Particle[] = [];
let next = 0;
while (body.length < BODY) {
  const chosen = candidates[next];
  body.push(chosen);
  nearest[next] = -1;
  let best = -1;
  for (let i = 0; i < CANDIDATES; i++) {
    if (nearest[i] < 0) continue;
    const other = candidates[i];
    // 毛色交界两侧各自均匀:花纹边缘更利落
    const spread = other.at.distanceToSquared(chosen.at) * (1 + (HEAD_DENSITY ** 2 - 1) * other.head);
    if (spread < nearest[i]) nearest[i] = spread;
    if (nearest[i] > best) {
      best = nearest[i];
      next = i;
    }
  }
}
// 五官放最后:画在毛的上面
const particles = [...body, ...face];

// ── 动作 ──

const mixer = new AnimationMixer(scene);
const rig = new CatRig(scene);
const matrices = new Int16Array(FRAMES * bones.length * 12);
const skin = new Matrix4();
const fixed = (value: number): number => {
  const scaled = Math.round(value * FIXED);
  if (scaled < -32768 || scaled > 32767) throw new Error(`value out of fixed-point range: ${value}`);
  return scaled;
};

function capture(frame: number): void {
  scene.updateMatrixWorld(true);
  bones.forEach((bone, j) => {
    skin.multiplyMatrices(bone.matrixWorld, boneInverses[j]);
    const e = skin.elements;
    for (let row = 0; row < 3; row++) for (let column = 0; column < 4; column++) matrices[(frame * bones.length + j) * 12 + row * 4 + column] = fixed(e[column * 4 + row]);
  });
}

for (const name of Object.keys(CLIPS) as ClipName[]) {
  const [start, count] = CLIPS[name];
  mixer.stopAllAction();
  if (name === "walk" || name === "run") {
    const clip = animations.find((c) => c.name === name);
    if (!clip) throw new Error(`missing cat clip: ${name}`);
    const action = mixer.clipAction(clip).play();
    Object.assign(rig.now, POSES.stand);
    for (let i = 0; i < count; i++) {
      action.time = (i / count) * clip.duration;
      mixer.update(0);
      rig.apply(1, 0);
      rig.face(0, 0.08, 1);
      capture(start + i);
    }
    continue;
  }
  Object.assign(rig.now, POSES[name]);
  for (let i = 0; i < count; i++) {
    // 尾巴摆动的角频率是 1.7(见 CatRig.swish):一个周期正好首尾相接
    rig.apply(0, ((i / count) * Math.PI * 2) / 1.7);
    // 蜷着时头随身体弯过去,与 cat.ts 一致
    rig.face(rig.lean, 0, 1);
    capture(start + i);
  }
}

// ── 写出 ──

const bytes = new ArrayBuffer(HEADER * 2 + particles.length * STRIDE + matrices.byteLength);
new Uint16Array(bytes, 0, HEADER).set([body.length, face.length, bones.length, FRAMES, headJoint]);
const pivot = new Vector3().applyMatrix4(boneInverses[headJoint].clone().invert());
new Int16Array(bytes, 0, HEADER).set([pivot.x, pivot.y, pivot.z].map(fixed), 5);
const view = new DataView(bytes, HEADER * 2);
const unit = (value: number) => Math.round(Math.min(1, Math.max(0, value)) * 255);
particles.forEach((p, i) => {
  const o = i * STRIDE;
  [p.at.x, p.at.y, p.at.z].forEach((value, k) => view.setInt16(o + k * 2, fixed(value), true));
  [p.normal.x, p.normal.y, p.normal.z].forEach((value, k) => view.setInt8(o + 6 + k, Math.round(value * 127)));
  [p.joints[0], p.joints[1], unit(p.weight), unit(p.white), p.kind, unit(p.head), unit(p.aux)].forEach((value, k) => view.setUint8(o + 9 + k, value));
});
new Int16Array(bytes, HEADER * 2 + particles.length * STRIDE).set(matrices);
await writeFile(new URL("home/companion/cat.bin", root), new Uint8Array(bytes));
console.log(`cat.bin: ${particles.length} particles (${face.length} face), ${bones.length} bones, ${FRAMES} frames, ${bytes.byteLength} bytes`);
