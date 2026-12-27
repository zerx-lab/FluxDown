/**
 * 开发者。动画风格的角色 + 动捕动作,在动捕之上做这些修正:
 * 1. 按状态混合循环动作,空闲时随机插入挠头、转脖子、打哈欠等小动作;
 * 2. 双腿反解:动捕只给髋的位置,脚按状态踩在地上,膝盖朝前;
 * 3. 双手反解:写代码时落在键盘上,敲哪个键那个键就下去;刷手机时右手举着手机,拇指往上划;闲着的手搭在大腿上;
 * 4. 视线、眨眼与表情:平时盯屏幕或手机,有人逗他时看过来;盯构建时镜片反光;
 * 5. 头发跟着头甩。
 */
import {
  AnimationMixer,
  BufferAttribute,
  BufferGeometry,
  ExtrudeGeometry,
  Euler,
  Group,
  LoopOnce,
  LoopRepeat,
  MathUtils,
  Matrix4,
  Mesh,
  MeshStandardMaterial,
  Quaternion,
  Shape,
  SkinnedMesh,
  Vector2,
  Vector3,
  type AnimationAction,
  type Object3D,
  type SpotLight,
} from "three";
import type { Mood } from "@/lib/room";
import type { Assets } from "./assets";
import { aim, bend, localDirection, orient, palmFacing, reach, roll, rotateWorld } from "./bones";
import { createGear, LENS_AT, type GearLight } from "./gear";
import { KEYS, lit, type LitOptions, type Shared } from "./shading";
import { CHAIR, KEYBOARD, MONITOR, SIDE_SCREEN, SPOTS, type Spot } from "./space";

type Loop = "work" | "rest" | "phone";
type Gesture = "yawn" | "scratch" | "neck" | "look" | "face" | "wave";

const PHALANGES = ["Proximal", "Intermediate", "Distal"] as const;

const LOOPS: readonly Loop[] = ["work", "rest", "phone"];
const FIDGETS: readonly Gesture[] = ["scratch", "neck", "face", "look", "yawn"];
/** 会抬右手的小动作;左手在所有小动作里都不动 */
const RIGHT_HANDED: ReadonlySet<string> = new Set<Gesture>(["yawn", "scratch", "face", "wave"]);
/** 各循环动作里哪只手闲着、可以搭在腿上 */
const IDLE: Record<Loop, Record<"L" | "R", number>> = { work: { L: 0, R: 0 }, rest: { L: 1, R: 1 }, phone: { L: 1, R: 0 } };

interface Pose {
  loop: Loop;
  /** 椅子朝向:0 = 面向桌子,正值 = 向右转向屋里 */
  turn: number;
  /** 看他正脸该站的方位,避开显示器 */
  face: number;
  /** 坐定后头在椅子轴心前方多远(米):往后靠时是负数 */
  lean: number;
  /** 左右脚踝的落点:[离中线多远, 离座椅多远](米),要避开椅子的五爪底座 */
  left: readonly [number, number];
  right: readonly [number, number];
  /** 脚尖外撇(弧度) */
  out: number;
  /** 手腕搭在大腿上的位置:0 = 髋,1 = 膝。上身越往后靠,手够得越近 */
  lap: number;
}
const POSE: Record<Mood, Pose> = {
  coding: { loop: "work", turn: 0, face: 0.86, lean: 0.055, left: [0.13, 0.42], right: [0.13, 0.37], out: 0.12, lap: 0.6 },
  building: { loop: "rest", turn: 0.28, face: 0.98, lean: 0.035, left: [0.14, 0.44], right: [0.13, 0.36], out: 0.12, lap: 0.6 },
  // 右脚收在椅子旁,落在两根爪之间
  phone: { loop: "phone", turn: 2.35, face: 1.95, lean: -0.13, left: [0.14, 0.52], right: [0.17, 0.24], out: 0.25, lap: 0.45 },
  sleeping: { loop: "rest", turn: 0.5, face: 1.15, lean: 0, left: [0.17, 0.62], right: [0.16, 0.55], out: 0.3, lap: 0.5 },
};
/** `ankle`:平踩时脚踝离地;`splay`:膝盖外撇;`lift`:挪脚时最多抬多高;`heel` / `beat`:抖腿时脚跟抬起的角度(脚跟约 3.5 厘米)与角速度(4.5 Hz) */
const LEG = { ankle: 0.121, splay: 0.12, lift: 0.05, heel: 0.175, beat: Math.PI * 9 } as const;
/** `raise`:手腕高出大腿轴线(大腿半径 0.08 + 手掌厚);`inward`:手指内偏;`elbow`:手肘的朝向 [外, 后] */
const LAP = { raise: 0.108, inward: 0.2, elbow: [0.7, 0.75] } as const;
interface Cloth {
  /** 撑开(正)或收紧(负)多少米,按站姿高度从 `none` 到 `full` 逐渐生效 */
  push: number;
  none: number;
  full: number;
  /** 站姿高度从前者降到后者时,逐渐开始被大腿托起。袖子在初始姿势里是平举的,不在这个高度 */
  drape?: readonly [number, number];
}
/** 坐下后衣摆与裤腰会互相穿插:裤腰收进去,下摆撑开并搭在大腿上 */
const CLOTH: Record<string, Cloth> = {
  trousers: { push: -0.022, none: 0.8, full: 0.9 },
  hoodie: { push: 0.012, none: 0.98, full: 0.88, drape: [1.08, 1.02] },
};
/** 键盘各行:行首横坐标与键宽(以标准键为 1) */
const ROWS: readonly (readonly number[])[] = [
  [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2],
  [1.5, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1.5],
  [1.75, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2.25],
  [2.25, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1.75, 1],
  [1.25, 1.25, 1.25, 6.25, 1.25, 1.25, 1, 1],
];
const UNIT = 0.0228;

/** 手形:四指三节的弯曲、拇指的内收与弯曲(弧度,正值朝掌心) */
interface Grip {
  fingers: readonly [number, number, number];
  thumb: readonly [number, number, number];
}
const TYPING_GRIP: Grip = { fingers: [0.42, 0.62, 0.4], thumb: [0.34, 0.1, 0.15] };
/** 松松地搭着,指尖顺着膝盖垂下一点 */
const LAP_GRIP: Grip = { fingers: [0.14, 0.2, 0.14], thumb: [0.22, 0.1, 0.1] };
/** 手机横躺在四指上,指尖从另一侧扣回来,拇指搭在屏幕上 */
const PHONE_GRIP: Grip = { fingers: [0.3, 0.72, 0.62], thumb: [0.12, 0.35, 0.3] };
const PHONE = { w: 0.074, h: 0.152, d: 0.0085, r: 0.013 } as const;
/** 坐着时头骨离地,以及眼睛比头骨高多少 */
const HEAD = { y: 1.095, eyes: 0.05 } as const;
/** 举手机时手腕与屏幕相对眼睛的位置(随身体转) */
const HOLD = { wrist: new Vector3(-0.085, -0.31, 0.33), screen: new Vector3(-0.03, -0.23, 0.33) } as const;
/** 视线(弧度):`speed` 每秒最多转多少;`side` 左右极限;超过 `behind` 算在正背后,不换边,免得头来回甩 */
const GAZE = { speed: 4, side: 2, behind: 2.6 } as const;
/** 访客坐下时双手的归位键(食指:F 与 J)与空格键 */
const HOME = { L: 32, R: 35 } as const;
const SPACE = 57;
/** 敲键手形下,食指到小指的指尖比手腕偏内多少、靠前多少(米);`hover`:归位时整只手取的平均值;`thumb`:按空格时手腕后撤多少 */
const TIPS = { inward: [0.066, 0.042, 0.017, -0.007], ahead: [0.094, 0.111, 0.114, 0.11], hover: 0.11, thumb: 0.025 } as const;

/** 各材质的画法;五官贴着脸走同一个受光方向 */
const WARM = [1, 0.62, 0.66] as const;
const PAINT: Record<string, Omit<LitOptions, "key">> = {
  face: { shade: WARM, face: true, rim: 0.35 },
  skin: { shade: WARM, rim: 0.5 },
  mouth: { shade: WARM, face: true, rim: 0 },
  brow: { face: true, rim: 0 },
  lash: { face: true, rim: 0 },
  line: { face: true, rim: 0 },
  extra: { face: true, rim: 0 },
  white: { shade: [0.8, 0.8, 1], face: true, rim: 0 },
  // 眼睛自带一点亮度:暗处也有神
  iris: { face: true, rim: 0, emissive: "totalEmissiveRadiance += diffuseColor.rgb * 0.45;" },
  highlight: { face: true, rim: 0, emissive: "totalEmissiveRadiance += diffuseColor.rgb * 1.4;" },
  hair: { shade: [0.6, 0.6, 1], rim: 0.9 },
  hoodie: { shade: [0.5, 0.56, 1], rim: 0.5 },
  trousers: { shade: [0.6, 0.62, 1], rim: 0.4 },
  shoes: { shade: [0.5, 0.56, 1], rim: 0.3 },
};

/** 衣摆搭在大腿上:陷进大腿(髋到膝、由粗到细的胶囊)的顶点推到表面外。胶囊比裤腿粗两三厘米,低模的长三角形才不会擦进裤子。蒙皮之后执行,在世界坐标里算 */
const DRAPE_PARS = /* glsl */ `
  attribute float aDrape;
  uniform vec3 uThighs[4];
`;
const DRAPE = /* glsl */ `
  if (aDrape > 0.0) {
    vec3 hung = (modelMatrix * vec4(transformed, 1.0)).xyz;
    vec3 cloth = hung;
    for (int i = 0; i < 2; i++) {
      vec3 hip = uThighs[i * 2];
      vec3 bone = uThighs[i * 2 + 1] - hip;
      float span = length(bone);
      vec3 along = bone / span;
      float reach = dot(cloth - hip, along);
      // 髋关节以后是臀侧,不托
      if (reach <= 0.0) continue;
      vec3 off = cloth - hip - along * min(reach, span);
      float radius = mix(0.12, 0.095, min(reach / span, 1.0));
      float depth = length(off);
      if (depth >= radius) continue;
      vec3 above = normalize(vec3(0.0, 1.0, 0.0) - along * along.y);
      vec3 inner = cross(along, above);
      if (dot(inner, uThighs[2 - i * 2] - hip) < 0.0) inner = -inner;
      float inward = dot(off, inner);
      // 两腿之间只往上抬:沿径向推会把布料挤进另一条腿
      vec3 rest = inward > 0.0 ? inner * inward + above * sqrt(radius * radius - inward * inward) : off * (radius / max(depth, 1e-4));
      cloth += (rest - off) * smoothstep(0.0, 0.05, reach) * aDrape;
    }
    vec3 lifted = cloth - hung;
    float amount = length(lifted);
    if (amount > 1e-5) {
      // 模型矩阵只有旋转和平移,右乘即逆旋转
      transformed += lifted * mat3(modelMatrix);
      // 法线跟着转向推开的方向;里层布料背对它,不动
      vec3 toward = mat3(viewMatrix) * (lifted / amount);
      vNormal = normalize(mix(vNormal, toward, 0.6 * smoothstep(0.0, 0.02, amount) * clamp(dot(vNormal, toward) * 4.0, 0.0, 1.0)));
    }
  }
`;

/** 眼球最多转多少弧度:虹膜是贴在眼眶里的薄片,再多就钻到眼皮后面,只剩眼白。往上余量最小 */
const EYE_TURN = { up: 0.09, down: 0.15, side: 0.2 } as const;

const DECALS: ReadonlySet<string> = new Set(["brow", "lash", "line", "extra"]);

const RIGHT = new Vector3(1, 0, 0);
const UP = new Vector3(0, 1, 0);
const spot = new Vector3();
const hip = new Vector3();
const thigh = new Vector3();
const above = new Vector3();
const pole = new Vector3();
const heading = new Quaternion();
const tilt = new Quaternion();
const facing = new Quaternion();
const step = new Vector2();
const sight = new Vector3();

/** 相对身体的 [左右, 上下] 角度换算成世界方向 */
const direction = ({ x, y }: Vector2, body: Quaternion, out: Vector3): Vector3 => out.set(Math.sin(x) * Math.cos(y), Math.sin(y), Math.cos(x) * Math.cos(y)).applyQuaternion(body);

/**
 * 沿水平方向把一段布料撑开或收紧。只看位置、不看法线:接缝两侧与下摆的里外两层同进同退,不会裂开。
 * 顶点是量化过的整数,换算到米以后另存一份浮点坐标。须在初始姿势下调用。
 */
function resize(mesh: SkinnedMesh, { push, none, full, drape }: Cloth): void {
  const source = mesh.geometry.getAttribute("position");
  const { bones, boneInverses } = mesh.skeleton;
  const toWorld = new Matrix4().multiplyMatrices(bones[0].matrixWorld, boneInverses[0]).multiply(mesh.bindMatrix);
  const toLocal = toWorld.clone().invert();
  const moved = new BufferAttribute(new Float32Array(source.count * 3), 3);
  const hang = drape ? new BufferAttribute(new Float32Array(source.count), 1) : null;
  for (let i = 0; i < source.count; i++) {
    spot.fromBufferAttribute(source, i).applyMatrix4(toWorld);
    const amount = push * MathUtils.smoothstep((spot.y - none) / (full - none), 0, 1);
    if (drape) hang?.setX(i, MathUtils.smoothstep((spot.y - drape[0]) / (drape[1] - drape[0]), 0, 1));
    // 靠近中线的(裆部、大腿内侧)按比例少动,不会越过中线
    const scale = 1 + amount / Math.max(0.08, Math.hypot(spot.x, spot.z));
    spot.x *= scale;
    spot.z *= scale;
    spot.applyMatrix4(toLocal);
    moved.setXYZ(i, spot.x, spot.y, spot.z);
  }
  mesh.geometry.setAttribute("position", moved);
  if (hang) mesh.geometry.setAttribute("aDrape", hang);
}

/** 圆角机身,外轮廓带一圈倒角 */
function phoneBody(): BufferGeometry {
  const bevel = 0.0018;
  const { r } = PHONE;
  const x = PHONE.w / 2 - bevel;
  const y = PHONE.h / 2 - bevel;
  const shape = new Shape();
  shape.moveTo(-x + r, -y).lineTo(x - r, -y).quadraticCurveTo(x, -y, x, -y + r).lineTo(x, y - r).quadraticCurveTo(x, y, x - r, y).lineTo(-x + r, y).quadraticCurveTo(-x, y, -x, y - r).lineTo(-x, -y + r).quadraticCurveTo(-x, -y, -x + r, -y);
  const depth = PHONE.d - bevel * 2;
  return new ExtrudeGeometry(shape, { depth, bevelEnabled: true, bevelThickness: bevel, bevelSize: bevel, bevelSegments: 3, curveSegments: 8 }).translate(0, 0, -depth / 2);
}

/** 背面:品牌蓝手机壳、下载箭头、三颗镜头的相机岛;侧边是金属框 */
const PHONE_BACK = /* glsl */ `
  if (vPhone.z < -0.5) {
    vec2 p = vec2(-vPhone.x, vPhone.y);
    float px = fwidth(p.x) + 1e-5;
    vec3 c = vec3(0.045, 0.22, 0.92);
    // 箭头:竖杆 + 箭尖
    vec2 a = p - vec2(0.0, -0.012);
    float stem = max(abs(a.x) - 0.0032, abs(a.y - 0.006) - 0.012);
    float tip = max(abs(a.x) + a.y + 0.004 - 0.011, -a.y - 0.0155);
    c = mix(vec3(0.95), c, smoothstep(-px, px, min(stem, max(tip, a.y + 0.004))));
    vec2 q = abs(p - vec2(-0.0165, 0.0535)) - vec2(0.0105);
    float island = length(max(q, 0.0)) - 0.0045;
    c = mix(vec3(0.02, 0.09, 0.5), c, smoothstep(-px, px, island));
    for (int i = 0; i < 3; i++) {
      vec2 at = i == 0 ? vec2(-0.0225, 0.0595) : i == 1 ? vec2(-0.0225, 0.0475) : vec2(-0.0108, 0.0535);
      float lens = length(p - at);
      c = mix(vec3(0.5, 0.55, 0.65), c, smoothstep(-px, px, lens - 0.0052));
      c = mix(vec3(0.004, 0.005, 0.012), c, smoothstep(-px, px, lens - 0.0042));
      c = mix(vec3(0.25, 0.4, 0.9), c, smoothstep(-px, px, length(p - at - vec2(-0.0013, 0.0014)) - 0.0011));
    }
    diffuseColor.rgb = c;
  } else if (vPhone.z < 0.5) diffuseColor.rgb = vec3(0.36, 0.4, 0.5);
`;

/** 手机屏幕:一条往上滚的信息流 */
const PHONE_SCREEN = /* glsl */ `
  vec2 cell = abs(vPhone.xy) - vec2(0.0335, 0.071);
  if (vPhone.z > 0.5 && max(cell.x, cell.y) < 0.0) {
    float feed = (vPhone.y - uFeed) / 0.052;
    float post = floor(feed);
    float at = fract(feed);
    float seed = fract(sin(post * 47.3) * 921.7);
    float x = vPhone.x / 0.0335;
    vec3 picture = mix(vec3(0.1, 0.55, 1.0), vec3(1.0, 0.3, 0.75), seed);
    vec3 c = vec3(0.09, 0.12, 0.2);
    if (at < 0.6 && abs(x) < 0.86) c = picture * (0.5 + 0.5 * at);
    else if (at > 0.68 && at < 0.76 && x < 0.7 * seed + 0.1 && x > -0.86) c = vec3(0.85);
    else if (at > 0.82 && at < 0.88 && x < 0.4 && x > -0.86) c = vec3(0.4, 0.45, 0.55);
    totalEmissiveRadiance = c * 1.5;
  }
`;

/** 一缕会甩的头发 */
interface Strand {
  bone: Object3D;
  rest: Quaternion;
  x: number;
  z: number;
  vx: number;
  vz: number;
}

interface Arm {
  upper: Object3D;
  lower: Object3D;
  hand: Object3D;
  /** 食指到小指各三节 */
  fingers: Object3D[][];
  /** 拇指三节 */
  thumb: Object3D[];
  /** 初始姿势里肘尖的朝向(骨头本地坐标) */
  elbow: Vector3;
  /** 搭在大腿上的权重 */
  rest: number;
}

interface Leg {
  upper: Object3D;
  lower: Object3D;
  foot: Object3D;
  toes: Object3D;
  /** 初始姿势里膝盖的朝向(骨头本地坐标) */
  knee: Vector3;
  /** 站立时脚掌与脚趾平放的朝向,以及从脚趾根到脚踝的位移 */
  sole: Quaternion;
  tip: Quaternion;
  arch: Vector3;
  /** 当前落点、外撇与抬起的高度 */
  at: Vector3;
  out: number;
  lift: number;
}

/** 每个键帽的世界坐标,下标与烘焙模型里的键号一致。 */
export const KEY_AT: readonly Vector3[] = ROWS.flatMap((row, r) => {
  let x = KEYBOARD.x - 0.171;
  return row.map((w) => {
    const at = new Vector3(x + (w * UNIT) / 2, KEYBOARD.y, KEYBOARD.z - 0.047 + r * 0.0232);
    x += w * UNIT;
    return at;
  });
});

export class Person {
  /** 随椅子转动的整体 */
  readonly root = new Group();
  readonly head = new Vector3();
  /** 供接触阴影与碰撞使用的身体球:[骨头, 半径] */
  readonly body: readonly (readonly [Object3D, number])[];
  /** 左右小腿、左右脚、左右脚趾:猫绕着走 */
  readonly legs: readonly Object3D[];
  readonly meshes: SkinnedMesh[] = [];
  private readonly mixer: AnimationMixer;
  private readonly actions = new Map<string, AnimationAction>();
  private readonly bones: Record<"spine" | "neck" | "head" | "eyeL" | "eyeR", Object3D>;
  private readonly arms: Record<"L" | "R", Arm>;
  private readonly stance: Record<"L" | "R", Leg>;
  private readonly forward: Record<"head" | "neck", Vector3>;
  /** 眼球的静止朝向:动捕没有眼睛轨道,每帧要自己复位,否则转角会逐帧累积 */
  private readonly eyeRest: Record<"eyeL" | "eyeR", Quaternion>;
  /** 上一帧动捕给出的朝向,包括所有会被接着改的骨头:数值没变时混合器不会重写它们,不还原的话静止模式下每画一帧就多歪一点 */
  private readonly mocap: readonly { bone: Object3D; turn: Quaternion }[];
  private readonly faces: SkinnedMesh[] = [];
  /** 坐到他的位置上时要让开的部分:头、头发、眼镜与耳机 */
  private readonly headParts: Mesh[] = [];
  private readonly facing = { value: new Vector3(0, 0, 1) };
  /** 1 = 访客坐在他的位置上,从他眼里往外看 */
  private readonly inside = { value: 0 };
  /** 左髋、左膝、右髋、右膝的世界坐标:衣摆据此搭在大腿上 */
  private readonly thighs = { value: Array.from({ length: 4 }, (_, i) => new Vector3(0, -9 - i, 0)) };
  private readonly strands: Strand[] = [];
  private readonly lastHead = new Vector3();
  private readonly headSpeed = new Vector3();
  private readonly phone: Mesh;
  private readonly gear: Mesh[];
  private readonly lens: GearLight;
  private readonly feed = { value: 0 };
  private feedTo = 0;
  private nextSwipe = 1.5;
  private swipe = 0;
  private mood: Mood = "coding";
  private gesture: AnimationAction | null = null;
  private turn = 0;
  private typing = 0;
  private asleep = 0;
  private lapAt = 0;
  /** 抖腿的幅度,0..1 */
  private jiggle = 0;
  private nextFidget = 14;
  private nextBlink = 2;
  private blink = 0;
  /** 镜片闪光的剩余进度 */
  private glint = 0;
  private attention: { at: Vector3; until: number; smile: boolean } | null = null;
  private notice = 0;
  private smile = 0;
  /** 视线相对身体的 [左右, 上下] 角度:眼睛先到,头随后跟上 */
  private readonly gaze = new Vector2();
  private readonly nod = new Vector2();
  /** `at`:手腕的落点 */
  private readonly keys: Record<"L" | "R", { at: Vector3; key: number; next: number; press: number }>;
  /** 姿势用的时钟,动画停着时不走 */
  private clock = 0;
  /** 注意力用的时钟,一直走 */
  private now = 0;
  /** 动画停着,或访客坐在他的位置上:不做小动作 */
  private quiet = false;
  /** 每敲一下键触发 */
  onKey: ((key: number) => void) | null = null;

  constructor(
    assets: Assets,
    private readonly shared: Shared,
    private readonly chair: Object3D,
  ) {
    const { scene, clips } = assets.hero;
    scene.updateMatrixWorld(true);
    const bone = (name: string): Object3D => {
      const found = scene.getObjectByName(name);
      if (!found) throw new Error(`missing bone: ${name}`);
      return found;
    };

    scene.traverse((object) => {
      const strand = object.name.startsWith("strand_");
      if (strand) this.strands.push({ bone: object, rest: object.quaternion.clone(), x: 0, z: 0, vx: 0, vz: 0 });
      if (!(object instanceof SkinnedMesh)) return;
      const material = object.material as MeshStandardMaterial;
      const { name } = material;
      const paint = PAINT[name] ?? {};
      const onHead = paint.face === true || name === "hair";
      // 眉、睫毛、眼线是带透明边的薄片:写深度会被后期描出方框,还会挡住镜腿
      if (DECALS.has(name)) {
        material.transparent = true;
        material.alphaTest = 0;
        material.depthWrite = false;
      }
      lit(material, shared, {
        ...paint,
        key: `hero:${name}`,
        uniforms: paint.face ? { uFacing: this.facing } : { uInside: this.inside },
        // 坐在他的位置上时只留伸到桌前的小臂,帽兜、帽绳和腿都让开;竖屏的机位更靠后,切口跟着眼睛退,免得露出袖子的断面
        ...(onHead ? {} : { fragmentPars: "uniform float uInside;", color: "if (uInside > 0.5 && vWorld.z > clamp(cameraPosition.z - 0.25, -1.5, -1.31)) discard;" }),
        ...(CLOTH[name]?.drape ? { uniforms: { uInside: this.inside, uThighs: this.thighs }, vertexPars: DRAPE_PARS, vertexBody: DRAPE } : {}),
      });
      if (CLOTH[name]) resize(object, CLOTH[name]);
      if (onHead) this.headParts.push(object);
      if (object.morphTargetInfluences) this.faces.push(object);
      // 五官是贴在脸上的薄片,投影只会弄脏脸
      object.castShadow = !paint.face || name === "face";
      object.receiveShadow = !onHead;
      object.frustumCulled = false;
      this.meshes.push(object);
    });
    if (this.faces.length === 0) throw new Error("missing face mesh");

    const ahead = new Vector3(0, 0, 1);
    const arm = (side: "left" | "right"): Arm => ({
      upper: bone(`${side}UpperArm`),
      lower: bone(`${side}LowerArm`),
      hand: bone(`${side}Hand`),
      fingers: ["Index", "Middle", "Ring", "Little"].map((finger) => PHALANGES.map((part) => bone(`${side}${finger}${part}`))),
      thumb: PHALANGES.map((part) => bone(`${side}Thumb${part}`)),
      elbow: localDirection(bone(`${side}UpperArm`), new Vector3(0, 0, -1)),
      rest: 0,
    });
    this.arms = { L: arm("left"), R: arm("right") };
    const leg = (side: "left" | "right"): Leg => {
      const upper = bone(`${side}UpperLeg`);
      const foot = bone(`${side}Foot`);
      const toes = bone(`${side}Toes`);
      return {
        upper,
        lower: bone(`${side}LowerLeg`),
        foot,
        toes,
        knee: localDirection(upper, ahead),
        sole: foot.getWorldQuaternion(new Quaternion()),
        tip: toes.getWorldQuaternion(new Quaternion()),
        arch: foot.getWorldPosition(new Vector3()).sub(toes.getWorldPosition(new Vector3())),
        at: new Vector3(),
        out: 0,
        lift: 0,
      };
    };
    this.stance = { L: leg("left"), R: leg("right") };
    this.legs = ["LowerLeg", "Foot", "Toes"].flatMap((part) => [bone(`left${part}`), bone(`right${part}`)]);
    this.settle(POSE.coding);
    this.bones = { spine: bone("chest"), neck: bone("neck"), head: bone("head"), eyeL: bone("leftEye"), eyeR: bone("rightEye") };

    // 眼镜与耳机先在初始姿势里就位,再交给头骨带着走
    const gear = createGear(shared);
    this.lens = gear.lens;
    gear.group.position.copy(this.bones.head.getWorldPosition(new Vector3())).add(LENS_AT);
    scene.add(gear.group);
    gear.group.updateMatrixWorld(true);
    this.bones.head.attach(gear.group);
    this.headParts.push(...gear.meshes);
    this.gear = gear.meshes;
    this.eyeRest = { eyeL: this.bones.eyeL.quaternion.clone(), eyeR: this.bones.eyeR.quaternion.clone() };
    this.forward = { head: localDirection(this.bones.head, ahead), neck: localDirection(this.bones.neck, ahead) };
    this.body = [
      [bone("hips"), 0.2],
      [bone("chest"), 0.2],
      [bone("head"), 0.14],
      [bone("leftLowerLeg"), 0.1],
      [bone("rightLowerLeg"), 0.1],
      [bone("leftFoot"), 0.075],
      [bone("rightFoot"), 0.075],
      [bone("leftHand"), 0.05],
      [bone("rightHand"), 0.05],
    ];

    this.mixer = new AnimationMixer(scene);
    for (const clip of clips) {
      const action = this.mixer.clipAction(clip);
      const looping = LOOPS.includes(clip.name as Loop);
      action.setLoop(looping ? LoopRepeat : LoopOnce, looping ? Number.POSITIVE_INFINITY : 1);
      action.clampWhenFinished = true;
      if (looping) {
        action.play();
        action.setEffectiveWeight(0);
      }
      this.actions.set(clip.name, action);
    }
    this.mixer.addEventListener("finished", ({ action }) => {
      if (action !== this.gesture) return;
      this.gesture = null;
      action.fadeOut(0.5);
    });

    // 坐标对齐:以「写代码」动作的骨盆为准坐到椅面上
    this.weigh("work", 1);
    this.mixer.update(0);
    scene.updateMatrixWorld(true);
    const limbs = [this.arms.L, this.arms.R].flatMap(({ upper, lower, hand, fingers, thumb }) => [upper, lower, hand, ...fingers.flat(), ...thumb]);
    this.mocap = [this.bones.spine, this.bones.neck, this.bones.head, ...limbs].map((joint) => ({ bone: joint, turn: joint.quaternion.clone() }));
    const pelvis = bone("hips").getWorldPosition(new Vector3());
    scene.position.set(-pelvis.x, CHAIR.seat + 0.1 - pelvis.y, -pelvis.z);
    this.root.position.set(CHAIR.x, 0, CHAIR.z + 0.03);
    this.root.add(scene);

    this.phone = new Mesh(
      phoneBody(),
      lit(new MeshStandardMaterial({ color: 0x0b0c0f, roughness: 0.6 }), shared, {
        key: "phone",
        color: PHONE_BACK,
        rim: 0.4,
        emissive: PHONE_SCREEN,
        fragmentPars: "varying vec3 vPhone; uniform float uFeed;",
        vertexPars: "varying vec3 vPhone;",
        vertexBody: "vPhone = vec3(position.xy, normal.z);",
        uniforms: { uFeed: this.feed },
      }),
    );
    this.phone.castShadow = true;
    this.phone.visible = false;
    // 屏幕朝掌心一侧,机身与四指成一个夹角;跟着手骨走
    const long = new Vector3(0.57, 0, -0.82).normalize();
    const screen = new Vector3(0, -1, 0);
    this.phone.quaternion.setFromRotationMatrix(new Matrix4().makeBasis(new Vector3().crossVectors(long, screen), long, screen));
    this.phone.position.set(0.078, -0.0225, -0.004).addScaledVector(long, 0.03);
    this.arms.R.hand.add(this.phone);

    const wrist = (x: number) => new Vector3(KEYBOARD.x + x, KEYBOARD.y + 0.062, KEYBOARD.z + 0.128);
    this.keys = { L: { at: wrist(-0.1), key: HOME.L, next: 0.2, press: 0 }, R: { at: wrist(0.1), key: HOME.R, next: 0.35, press: 0 } };
  }

  private weigh(loop: Loop, weight: number): void {
    this.actions.get(loop)?.setEffectiveWeight(weight);
  }

  /** 不经过渡,直接把脚与闲着的手放到位。 */
  private settle(pose: Pose): void {
    this.lapAt = pose.lap;
    for (const side of ["L", "R"] as const) {
      const [x, z] = side === "L" ? pose.left : pose.right;
      const leg = this.stance[side];
      leg.at.set(side === "L" ? x : -x, 0, z);
      leg.out = pose.out;
      leg.lift = 0;
      this.arms[side].rest = IDLE[pose.loop][side];
    }
  }

  setMood(mood: Mood, instant: boolean): void {
    this.mood = mood;
    this.nextFidget = 8 + Math.random() * 10;
    if (!instant) return;
    const pose = POSE[mood];
    this.turn = pose.turn;
    this.asleep = mood === "sleeping" ? 1 : 0;
    this.typing = mood === "coding" ? 1 : 0;
    this.settle(pose);
    for (const loop of LOOPS) this.weigh(loop, loop === pose.loop ? 1 : 0);
  }

  get current(): Mood {
    return this.mood;
  }

  /** 看向某处一会儿;`smile` 时带一点笑。 */
  notify(at: Vector3, seconds: number, smile = false): void {
    if (this.mood === "sleeping" && !smile) return;
    // 光标悬停每帧都会叫他一次,不能盖掉更长的那次
    if (!smile && this.attention && this.attention.until > this.now + seconds) return;
    if (!this.attention) this.glint = 1;
    this.attention = { at, until: this.now + seconds, smile };
  }

  /** 他正脸前的站位。按坐定后的姿势算:状态刚变时椅子还没转过去,头也还没靠到位。 */
  portrait(): Spot {
    const { face, turn, lean } = POSE[this.mood];
    const x = this.root.position.x + Math.sin(turn) * lean;
    const z = this.root.position.z - Math.cos(turn) * lean;
    return { ...SPOTS.him, at: new Vector3(x + Math.sin(face) * 1.06, HEAD.y + 0.07, z - Math.cos(face) * 1.06), look: new Vector3(x, HEAD.y + 0.03, z) };
  }

  play(name: Gesture): void {
    const action = this.actions.get(name);
    if (!action || this.quiet || this.gesture === action) return;
    this.gesture?.fadeOut(0.35);
    this.gesture = action;
    action.reset().setEffectiveWeight(1).fadeIn(0.4).play();
  }

  /** `strike`:访客在自己的键盘上敲键时,他的手跟着敲对应的键。 */
  strike(key: number): void {
    const side = KEY_AT[key].x < KEYBOARD.x ? "L" : "R";
    this.keys[side].key = key;
    this.keys[side].press = 1;
    this.keys[side].next = 0.6;
    this.onKey?.(key);
  }

  update(dt: number, still: boolean, seated: boolean): void {
    this.now += dt;
    if (!still) this.clock += dt;
    this.quiet = still || seated;
    const pose = POSE[seated ? "coding" : this.mood];
    const ease = still ? 1 : 1 - Math.exp(-dt * 3.2);
    const follow = still ? 1 : 1 - Math.exp(-dt * 2.2);
    this.turn += (pose.turn - this.turn) * follow;
    this.root.rotation.y = Math.PI - this.turn;
    this.chair.rotation.y = -this.turn;
    // 椅子模型的原点在屋子中央:绕椅子中心转
    this.chair.position.set(CHAIR.x - Math.cos(this.turn) * CHAIR.x + Math.sin(this.turn) * CHAIR.z, 0, CHAIR.z - Math.sin(this.turn) * CHAIR.x - Math.cos(this.turn) * CHAIR.z);

    if (seated && this.gesture) {
      // 访客坐下了,手要马上回到键盘上;停着时淡出不会走,直接撤掉
      if (still) this.gesture.stop();
      else this.gesture.fadeOut(0.35);
      this.gesture = null;
    }
    let busy = this.gesture ? this.gesture.getEffectiveWeight() : 0;
    if (this.gesture && this.gesture.time > this.gesture.getClip().duration - 0.05) busy = 0;
    for (const loop of LOOPS) {
      const action = this.actions.get(loop);
      if (!action) continue;
      const base = action.getEffectiveWeight();
      // 小动作期间循环动作让位;举着手机时手不离机
      const full = loop === "phone" ? 1 : 1 - busy * 0.95;
      action.setEffectiveWeight(MathUtils.lerp(base, loop === pose.loop ? full : 0, ease));
    }
    if (!still) {
      this.nextFidget -= dt;
      if (this.nextFidget < 0 && !this.gesture && this.mood !== "sleeping" && !this.quiet) {
        // 刷手机时双手被占着,只转转脖子
        this.play(this.mood === "phone" ? "neck" : FIDGETS[Math.floor(Math.random() * FIDGETS.length)]);
        this.nextFidget = 16 + Math.random() * 22;
      }
    }
    for (const { bone, turn } of this.mocap) bone.quaternion.copy(turn);
    this.mixer.update(still ? 0 : dt);
    for (const { bone, turn } of this.mocap) turn.copy(bone.quaternion);
    this.root.updateMatrixWorld(true);
    this.stand(dt, still, pose, follow);

    const typing = pose.loop === "work" ? 1 - busy : 0;
    this.typing += (typing - this.typing) * ease;
    this.asleep += ((this.mood === "sleeping" && !seated && this.notice < 0.2 ? 1 : 0) - this.asleep) * ease;
    this.doze();
    this.type(dt, still, seated);
    this.rest(pose, busy, ease);
    this.look(dt, still, pose);
    this.expression(dt, still);
    this.hold(dt, still, pose.loop);
    this.bones.head.getWorldPosition(this.head);
    this.facing.value.copy(this.forward.head).applyQuaternion(this.bones.head.getWorldQuaternion(new Quaternion()));
    this.sway(dt, still);
  }

  /** 头发跟着头甩:头一动,发梢慢半拍再弹回来。 */
  private sway(dt: number, still: boolean): void {
    if (still || dt === 0) return;
    const velocity = this.head.clone().sub(this.lastHead).divideScalar(dt);
    this.lastHead.copy(this.head);
    const jerk = velocity.clone().sub(this.headSpeed).applyQuaternion(this.root.quaternion.clone().invert());
    this.headSpeed.copy(velocity);
    this.strands.forEach((strand, i) => {
      strand.vx += (-strand.x * 90 - strand.vx * 9) * dt + MathUtils.clamp(jerk.z, -0.4, 0.4) * 2.2;
      strand.vz += (-strand.z * 90 - strand.vz * 9) * dt - MathUtils.clamp(jerk.x, -0.4, 0.4) * 2.2;
      strand.x = MathUtils.clamp(strand.x + strand.vx * dt, -0.35, 0.35);
      strand.z = MathUtils.clamp(strand.z + strand.vz * dt, -0.35, 0.35);
      const drift = Math.sin(this.clock * 1.1 + i * 1.9) * 0.012;
      strand.bone.quaternion.copy(strand.rest).multiply(new Quaternion().setFromEuler(new Euler(strand.x + drift, 0, strand.z + drift)));
    });
  }

  /** 双脚踩在地上:动捕的腿是照另一把椅子录的,只留髋的位置,其余由落点反解。 */
  private stand(dt: number, still: boolean, pose: Pose, follow: number): void {
    const quick = still ? 1 : 1 - Math.exp(-dt * 8);
    // 盯构建时右腿一阵一阵地抖:频率不变,只缓慢改幅度
    const burst = pose === POSE.building && !still ? MathUtils.smoothstep(Math.sin(this.clock * 0.5) + 0.5 * Math.sin(this.clock * 1.3), 0.3, 0.9) : 0;
    this.jiggle += (burst - this.jiggle) * quick;
    const heel = LEG.heel * this.jiggle * (0.5 - 0.5 * Math.cos(this.clock * LEG.beat));
    const swivel = Math.abs(pose.turn - this.turn);
    for (const side of ["L", "R"] as const) {
      const leg = this.stance[side];
      const outward = side === "L" ? 1 : -1;
      const [x, z] = side === "L" ? pose.left : pose.right;
      spot.set(x * outward, 0, z);
      leg.at.lerp(spot, follow);
      leg.out += (pose.out - leg.out) * follow;
      // 没到位或椅子还在转时把脚提起来,免得贴着地滑
      leg.lift += (Math.min(LEG.lift, leg.at.distanceTo(spot) * 0.25 + swivel * 0.05) - leg.lift) * quick;

      heading.setFromAxisAngle(UP, outward * leg.out);
      tilt.setFromAxisAngle(RIGHT, side === "R" ? heel : 0);
      // 脚跟绕脚趾根抬起,脚趾留在地上
      spot.copy(leg.arch).applyQuaternion(tilt).sub(leg.arch).applyQuaternion(heading).add(leg.at);
      spot.y += LEG.ankle + leg.lift;
      this.root.localToWorld(spot);
      pole.set(outward * LEG.splay, 0, 1).applyQuaternion(this.root.quaternion);
      bend(leg.upper, leg.lower, leg.foot, leg.knee, spot, pole, 1);
      heading.premultiply(this.root.quaternion);
      orient(leg.foot, facing.copy(heading).multiply(tilt).multiply(leg.sole), 1);
      orient(leg.toes, facing.copy(heading).multiply(leg.tip), 1);
      const first = side === "L" ? 0 : 2;
      leg.upper.getWorldPosition(this.thighs.value[first]);
      leg.lower.getWorldPosition(this.thighs.value[first + 1]);
    }
  }

  /** 闲着的手搭在自己的大腿上,掌心朝下;右手去挠头、挥手时让开。 */
  private rest(pose: Pose, busy: number, ease: number): void {
    this.lapAt += (pose.lap - this.lapAt) * ease;
    const away = this.gesture && RIGHT_HANDED.has(this.gesture.getClip().name) ? busy : 0;
    for (const side of ["L", "R"] as const) {
      const arm = this.arms[side];
      arm.rest += (IDLE[pose.loop][side] * (side === "R" ? 1 - away : 1) - arm.rest) * ease;
      if (arm.rest < 0.01) continue;
      const leg = this.stance[side];
      const outward = side === "L" ? 1 : -1;
      leg.upper.getWorldPosition(hip);
      leg.lower.getWorldPosition(thigh).sub(hip);
      spot.copy(hip).addScaledVector(thigh, this.lapAt);
      thigh.normalize();
      above.copy(UP).addScaledVector(thigh, -thigh.y).normalize();
      spot.addScaledVector(above, LAP.raise);
      pole.set(outward * LAP.elbow[0], 0, -LAP.elbow[1]).applyQuaternion(this.root.quaternion);
      bend(arm.upper, arm.lower, arm.hand, arm.elbow, spot, pole, arm.rest);
      // 手指顺着大腿、略微内偏,掌心贴着腿面
      thigh.add(pole.set(-outward * LAP.inward, 0, 0).applyQuaternion(this.root.quaternion));
      palmFacing(side, thigh, above.negate(), facing);
      roll(arm.lower, arm.hand, facing, 0.5 * arm.rest);
      orient(arm.hand, facing, arm.rest);
      this.grip(side, LAP_GRIP, arm.rest, () => 0);
    }
  }

  /** 睡着:上身后仰、头歪向一侧,随呼吸起伏。 */
  private doze(): void {
    const breath = MathUtils.lerp(Math.sin(this.clock * 1.7), Math.sin(this.clock * 1.1), this.asleep) * 0.012;
    const right = new Vector3(1, 0, 0).applyQuaternion(this.root.quaternion);
    rotateWorld(this.bones.spine, new Quaternion().setFromAxisAngle(right, -0.2 * this.asleep - breath));
    if (this.asleep < 0.01) return;
    const facing = new Vector3(0, 0, 1).applyQuaternion(this.root.quaternion);
    rotateWorld(this.bones.neck, new Quaternion().setFromAxisAngle(right, 0.34 * this.asleep));
    rotateWorld(this.bones.head, new Quaternion().setFromAxisAngle(facing, 0.42 * this.asleep));
  }

  /** 敲键盘。访客坐下后(`seated`)只跟着访客的按键动,没有按键时双手停在归位键上方。 */
  private type(dt: number, still: boolean, seated: boolean): void {
    const { uKeys } = this.shared;
    for (let i = 0; i < KEYS; i++) uKeys.value[i] *= still ? 0 : Math.exp(-dt * 18);
    if (this.typing < 0.01) return;
    for (const side of ["L", "R"] as const) {
      const hand = this.keys[side];
      if (!still) {
        hand.next -= dt;
        if (hand.next < 0 && seated) hand.key = HOME[side];
        else if (hand.next < 0) {
          // 左手管左半边,右手管右半边;连敲几下停一停
          let key: number;
          do key = Math.floor(Math.random() * 56);
          while (KEY_AT[key].x < KEYBOARD.x !== (side === "L"));
          hand.key = key;
          hand.press = 1;
          hand.next = Math.random() < 0.09 ? 0.8 + Math.random() * 1.6 : 0.11 + Math.random() * 0.2;
          if (this.typing > 0.8) this.onKey?.(key);
        }
      }
      hand.press *= still ? 0 : Math.exp(-dt * 11);
      if (seated || this.typing > 0.8) uKeys.value[hand.key] = Math.max(uKeys.value[hand.key], hand.press * 0.003);
      const { upper, lower, hand: wrist } = this.arms[side];
      const inward = side === "L" ? 1 : -1;
      const space = seated && hand.key === SPACE;
      let lead = hand.key % 4;
      if (seated) {
        // 近看要对得准:挑离得最近的手指,手腕挪到让它正好落在键上;空格用拇指,手只往后撤一点
        const home = KEY_AT[HOME[side]];
        const at = space ? home : KEY_AT[hand.key];
        const across = (at.x - home.x) * inward + TIPS.inward[0];
        lead = 0;
        for (let i = 1; i < 4; i++) if (Math.abs(TIPS.inward[i] - across) < Math.abs(TIPS.inward[lead] - across)) lead = i;
        const back = space ? TIPS.hover + TIPS.thumb : hand.next > 0 ? TIPS.ahead[lead] : TIPS.hover;
        // 再往前手臂就绷直了,数字行由指尖够
        spot.set(at.x - inward * TIPS.inward[lead], KEYBOARD.y + (space ? 0.054 : 0.062), Math.max(KEYBOARD.z + 0.065, at.z + back));
      } else {
        // 手腕悬在键盘前沿;落点只带动手腕一小部分,其余由手指完成
        const at = KEY_AT[hand.key];
        spot.set(KEYBOARD.x - inward * 0.1 + (at.x - KEYBOARD.x + inward * 0.08) * 0.4, KEYBOARD.y + 0.062, KEYBOARD.z + 0.128 + (at.z - KEYBOARD.z) * 0.35);
      }
      // 访客敲下的键已经响了,手要在两三帧内赶到
      hand.at.lerp(spot, still ? 1 : 1 - Math.exp(-dt * (seated && hand.next > 0 ? 45 : 16)));
      spot.copy(hand.at).y -= hand.press * 0.006;
      reach(upper, lower, wrist, spot, this.typing);
      // 掌心朝下、手指朝屏幕,留一点自然的内八;小指一侧略低
      orient(wrist, palmFacing(side, new Vector3(inward * 0.2, -0.06, -1), new Vector3(inward * 0.16, -1, 0), new Quaternion()), this.typing);
      const wiggle = seated ? 0.015 : 0.05;
      this.grip(side, TYPING_GRIP, this.typing, (i) => Math.sin(this.clock * 9 + i * 1.7 + (side === "L" ? 0 : 2)) * wiggle + (i === lead && !space ? hand.press * 0.3 : 0), space ? hand.press * 0.3 : 0);
    }
  }

  /** 摆出手形;`extra` 给每根手指(0 = 食指)附加一点弯曲。 */
  private grip(side: "L" | "R", { fingers, thumb }: Grip, weight: number, extra: (finger: number) => number, flick = 0): void {
    const curl = side === "L" ? 1 : -1;
    const turn = new Quaternion();
    const euler = new Euler();
    this.arms[side].fingers.forEach((finger, i) =>
      finger.forEach((part, j) => part.quaternion.slerp(turn.setFromEuler(euler.set(0, j === 0 ? (i - 1.2) * 0.07 * curl : 0, (fingers[j] + (j === 0 ? extra(i) : 0)) * curl)), weight)),
    );
    this.arms[side].thumb.forEach((part, j) => part.quaternion.slerp(turn.setFromEuler(euler.set(0, (thumb[j] + (j === 0 ? flick : 0)) * curl, 0.12 * curl)), weight));
  }

  /**
   * 看向目标。视线按相对身体的角度缓动、限速,从身前绕过去:
   * 直接插值目标点会从头旁边擦过,头几帧之内就甩过去了。
   */
  private look(dt: number, still: boolean, pose: Pose): void {
    if (this.attention && this.now > this.attention.until) this.attention = null;
    const { attention } = this;
    this.notice += ((attention ? 1 : 0) - this.notice) * (still ? 1 : 1 - Math.exp(-dt * 5));
    this.smile += ((attention?.smile ? 1 : 0) - this.smile) * (still ? 1 : 1 - Math.exp(-dt * 4));
    // 主屏看一阵,扭头瞄一眼侧屏
    const aside = this.clock % 11 > 7.4;
    const { neck, head } = this.bones;
    // 手机跟着头走,方向是固定的;读它的实际位置会和头的转动互相追
    if (!attention && pose.loop === "phone") spot.copy(HOLD.screen);
    else {
      if (attention) spot.copy(attention.at);
      else if (aside) spot.set(SIDE_SCREEN.x, SIDE_SCREEN.y, SIDE_SCREEN.z);
      else spot.set(MONITOR.x + Math.sin(this.clock * 0.7) * 0.2, MONITOR.y + Math.sin(this.clock * 0.43) * 0.07, MONITOR.z);
      spot.sub(head.getWorldPosition(sight));
      spot.y -= HEAD.eyes;
      spot.applyQuaternion(heading.copy(this.root.quaternion).invert());
    }
    let yaw = Math.atan2(spot.x, spot.z);
    if (Math.abs(yaw) > GAZE.behind) yaw = Math.abs(yaw) * (this.gaze.x < 0 ? -1 : 1);
    step.set(MathUtils.clamp(yaw, -GAZE.side, GAZE.side), Math.atan2(spot.y, Math.hypot(spot.x, spot.z))).sub(this.gaze);
    if (!still) step.multiplyScalar(1 - Math.exp(-dt * 9)).clampLength(0, GAZE.speed * dt);
    this.gaze.add(step);
    this.nod.lerp(this.gaze, still ? 1 : 1 - Math.exp(-dt * 10));
    const awake = 1 - this.asleep;
    direction(this.nod, this.root.quaternion, sight);
    aim(neck, this.forward.neck, sight, 0.5, 0.35 * this.notice * awake);
    aim(head, this.forward.head, sight, 0.9, (0.55 + 0.35 * this.notice) * awake);
    this.glance(awake);
  }

  /** 头转不到的那一点由眼睛补上;两眼共用一个角度,看近处也不会对眼。 */
  private glance(weight: number): void {
    const { eyeL, eyeR } = this.bones;
    eyeL.quaternion.copy(this.eyeRest.eyeL);
    eyeR.quaternion.copy(this.eyeRest.eyeR);
    eyeL.updateWorldMatrix(false, false);
    // 眼球骨的本地坐标:-z 朝脸前,+y 朝上
    const to = localDirection(eyeL, direction(this.gaze, this.root.quaternion, sight));
    const pitch = MathUtils.clamp(Math.atan2(to.y, Math.hypot(to.x, to.z)), -EYE_TURN.down, EYE_TURN.up);
    const yaw = MathUtils.clamp(Math.atan2(-to.x, -to.z), -EYE_TURN.side, EYE_TURN.side);
    const turn = new Quaternion().setFromEuler(new Euler(pitch * weight, yaw * weight, 0, "YXZ"));
    for (const eye of [eyeL, eyeR]) {
      eye.quaternion.multiply(turn);
      eye.updateWorldMatrix(false, true);
    }
  }

  private expression(dt: number, still: boolean): void {
    if (still) this.blink = this.glint = 0;
    else {
      this.nextBlink -= dt;
      if (this.nextBlink < 0) {
        this.blink = 1;
        this.nextBlink = 1.8 + Math.random() * 4;
      }
      this.blink = Math.max(0, this.blink - dt * 7);
      this.glint = Math.max(0, this.glint - dt * 1.7);
    }
    const lids = Math.max(this.asleep, Math.sin(this.blink * Math.PI));
    const yawn = this.gesture === this.actions.get("yawn") && this.gesture ? Math.sin(Math.min(1, this.gesture.time / this.gesture.getClip().duration) * Math.PI) ** 2 : 0;
    this.morph("blinkLeft", Math.max(lids, yawn * 0.8));
    this.morph("blinkRight", Math.max(lids, yawn * 0.8));
    this.morph("open", yawn * 0.85 + this.asleep * 0.1);
    this.morph("smile", this.smile * 0.9);
    this.morph("surprised", this.notice * (1 - this.smile) * 0.25);
    // 盯构建时皱一点眉
    this.morph("angry", this.mood === "building" ? 0.3 * (1 - this.notice) : 0);

    // 镜片:盯构建时整片反光看不见眼睛,一有人叫他就褪下去;回过神的瞬间闪一下
    const { uGlare, uSweep, uTime, uAlpha } = this.lens;
    const glare = this.mood === "building" ? 0.85 * (1 - this.notice) : 0;
    uGlare.value += (glare - uGlare.value) * (still ? 1 : 1 - Math.exp(-dt * 6));
    uSweep.value = this.glint > 0 ? 1 - this.glint : 0;
    uTime.value = this.clock;
    uAlpha.value = 1 - this.asleep;
  }

  private morph(name: string, value: number): void {
    for (const { morphTargetDictionary, morphTargetInfluences } of this.faces) {
      const index = morphTargetDictionary?.[name];
      if (index !== undefined && morphTargetInfluences) morphTargetInfluences[index] = value;
    }
  }

  /** 右手举着手机刷:掌心与屏幕朝着眼睛,拇指隔一会儿往上一划,信息流跟着滚。 */
  private hold(dt: number, still: boolean, loop: Loop): void {
    const weight = this.actions.get("phone")?.getEffectiveWeight() ?? 0;
    this.phone.visible = loop === "phone" && weight > 0.6;
    if (weight < 0.01) return;
    if (!still) {
      this.nextSwipe -= dt;
      if (this.nextSwipe < 0) {
        this.nextSwipe = 0.9 + Math.random() * 2.6;
        this.swipe = 1;
        this.feedTo += 0.03 + Math.random() * 0.06;
      }
      this.swipe = Math.max(0, this.swipe - dt * 2.6);
      this.feed.value += (this.feedTo - this.feed.value) * (1 - Math.exp(-dt * 7));
    }
    const { upper, lower, hand } = this.arms.R;
    const eyes = this.bones.head.getWorldPosition(new Vector3());
    eyes.y += HEAD.eyes;
    const wrist = this.root.localToWorld(this.root.worldToLocal(eyes.clone()).add(HOLD.wrist));
    reach(upper, lower, hand, wrist, weight);
    // 四指横过机身背面指向左上方,机身因此大致竖直
    const across = new Vector3(0.82, 0.57, 0).applyQuaternion(this.root.quaternion);
    orient(hand, palmFacing("R", across, eyes.sub(wrist), new Quaternion()), weight);
    this.grip("R", PHONE_GRIP, weight, () => 0, Math.sin(this.swipe * Math.PI) * 0.4);
  }

  /** 看手机时把屏幕光挪到手机上,照亮他的脸。 */
  phoneLight(light: SpotLight): boolean {
    if (!this.phone.visible) return false;
    this.phone.getWorldPosition(light.position);
    light.target.position.copy(this.head);
    // 点光离得太近会在胸口烧出光斑:沿视线退到手机背后,近似一块发光面
    light.position.addScaledVector(light.position.clone().sub(this.head).normalize(), 0.3);
    light.target.updateMatrixWorld();
    return true;
  }

  /** 视线高度的头部:坐到他的位置上时藏起来,只留影子。 */
  setHeadVisible(visible: boolean): void {
    this.inside.value = visible ? 0 : 1;
    for (const { material } of this.headParts) {
      for (const part of [material].flat()) {
        part.colorWrite = visible;
        part.depthWrite = visible && !DECALS.has(part.name);
      }
    }
  }

  dispose(): void {
    this.mixer.stopAllAction();
    for (const mesh of [...this.meshes, ...this.gear, this.phone]) {
      mesh.geometry.dispose();
      for (const material of [mesh.material].flat()) material.dispose();
    }
  }
}
