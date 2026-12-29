/**
 * 给窗台上的植物浇水:水壶从访客手边伸过去,倾斜、出水、收回;土随着落下的水滴变湿,耷拉的叶子弹起来。
 * 不碰 DOM;植物材质读 `wet` 与 `thirst`(见 interior.ts)。
 */
import {
  CatmullRomCurve3,
  CylinderGeometry,
  Group,
  IcosahedronGeometry,
  InstancedMesh,
  LatheGeometry,
  MathUtils,
  Matrix4,
  Mesh,
  MeshBasicMaterial,
  MeshStandardMaterial,
  Quaternion,
  TorusGeometry,
  TubeGeometry,
  Vector2,
  Vector3,
  type BufferGeometry,
} from "three";
import { mergeGeometries } from "three/examples/jsm/utils/BufferGeometryUtils.js";
import { lit, type Shared } from "./shading";
import { POT } from "./space";

export type PlantState = "thirsty" | "drinking" | "full";

/** 各段结束的时刻(秒):伸过来、倾斜、浇完、扶正、收走 */
const ARRIVED = 0.75;
const TILTED = 1.15;
const POURED = 3.3;
const UPRIGHT = 3.65;
const GONE = 4.3;

const TILT = 0.62;
/** 壶在花盆的哪一边:靠屋里、挨着墙角。放到窗前那边会衬着夜景,看着像在玻璃外面 */
const SIDE = new Vector3(0.9, 0, -0.43).normalize();
/** 莲蓬头中心,相对壶身中心 */
const ROSE = new Vector3(0.172, 0.074, 0);
/** 倾斜到位时莲蓬头的位置:盆沿外侧、叶子下面 */
const POUR_FROM = new Vector3(POT.x, 1.035, POT.z).addScaledVector(SIDE, 0.15);
/** 水离开莲蓬头的水平速度 */
const SPEED = 0.42;
/** 朝访客退开多远(米) */
const REACH = 0.6;

const DROPS = 72;
const RATE = 58;
/** 比真实重力小:水丝看得清 */
const GRAVITY = 4;
/** 落多少滴,土就全湿了 */
const SOAK = 70;

interface Drop {
  at: Vector3;
  velocity: Vector3;
  size: number;
  splash: boolean;
}

const UP = new Vector3(0, 1, 0);
const matrix = new Matrix4();
const turn = new Quaternion();
const direction = new Vector3();
const scale = new Vector3();
const rose = new Vector3();

function canGeometry(): BufferGeometry {
  const body = new LatheGeometry(
    [[0, -0.05], [0.05, -0.05], [0.054, -0.046], [0.047, 0.04], [0.05, 0.044], [0.05, 0.05], [0.044, 0.05], [0.041, 0.034], [0, 0.03]].map(([x, y]) => new Vector2(x, y)),
    36,
  );
  const spout = new TubeGeometry(new CatmullRomCurve3([new Vector3(0.042, -0.028, 0), new Vector3(0.085, -0.012, 0), new Vector3(0.125, 0.034, 0), new Vector3(0.162, 0.066, 0)]), 18, 0.0085, 10);
  const head = new CylinderGeometry(0.021, 0.009, 0.02, 20).rotateZ(-Math.PI / 2 + 0.72).translate(ROSE.x - 0.004, ROSE.y - 0.003, 0);
  const back = new TorusGeometry(0.036, 0.006, 10, 24, Math.PI).rotateZ(Math.PI / 2).translate(-0.048, 0, 0);
  const top = new TorusGeometry(0.04, 0.006, 10, 24, Math.PI).translate(0, 0.046, 0);
  const parts = [body, spout, head, back, top];
  const merged = mergeGeometries(parts);
  for (const part of parts) part.dispose();
  if (!merged) throw new Error("watering can geometry mismatch");
  return merged;
}

export class Watering {
  readonly group = new Group();
  /** 土有多湿 0..1 */
  readonly wet = { value: 0 };
  /** 叶子耷拉多少;弹起来时会短暂越过 0 */
  readonly thirst = { value: 1 };
  private lift = 0;
  private readonly can: Mesh;
  private readonly water: InstancedMesh;
  /** 倾斜到位时壶身的位置 */
  private readonly hold: Vector3;
  /** 收起时相对 `hold` 的位置:访客那一侧 */
  private readonly away = new Vector3();
  private drops: Drop[] = [];
  /** 欠着还没出的水滴,不足一滴的留到下一帧 */
  private debt = 0;
  /** null = 没在浇;负数 = 等人走到跟前 */
  private clock: number | null = null;
  private current: PlantState = "thirsty";

  constructor(
    shared: Shared,
    private readonly onState: (state: PlantState) => void,
  ) {
    this.can = new Mesh(canGeometry(), lit(new MeshStandardMaterial({ color: 0xe2a63c, roughness: 0.42 }), shared, { key: "can", rim: 0.6 }));
    this.can.castShadow = this.can.receiveShadow = true;
    this.can.visible = false;
    this.can.rotation.set(0, Math.atan2(SIDE.z, -SIDE.x), -TILT, "YZX");
    this.hold = POUR_FROM.clone().sub(rose.copy(ROSE).applyEuler(this.can.rotation));
    // 不写深度:墨线按深度勾边,水滴写进去会变成一串黑点
    this.water = new InstancedMesh(new IcosahedronGeometry(1, 1), new MeshBasicMaterial({ color: 0x9fd4ff, transparent: true, opacity: 0.85, depthWrite: false }), DROPS);
    this.water.frustumCulled = false;
    this.water.count = 0;
    this.group.add(this.can, this.water);
  }

  /**
   * 开始浇;正在浇时不理会。返回这一下是否会出水。
   * `eye`:浇水时访客的眼睛;`wait`:先等几秒让人走过去;`still`:动画停着,直接浇好。
   */
  start(eye: Vector3, wait: number, still: boolean): boolean {
    if (this.clock !== null) return false;
    if (still) {
      this.finish();
      return false;
    }
    this.away.subVectors(eye, this.hold);
    this.away.setLength(Math.min(REACH, this.away.length() * 0.55)).y -= 0.16;
    this.clock = -wait;
    this.enter("drinking");
    return true;
  }

  private enter(state: PlantState): void {
    if (state === this.current) return;
    this.current = state;
    this.onState(state);
  }

  private finish(): void {
    this.clock = null;
    this.can.visible = false;
    this.drops = [];
    this.wet.value = 1;
    this.enter("full");
  }

  update(dt: number, still: boolean): void {
    if (still) {
      if (this.clock !== null) this.finish();
      this.thirst.value = this.current === "thirsty" ? 1 : 0;
      this.lift = 0;
    } else {
      if (this.clock !== null) this.pour(this.clock + dt, dt);
      // 欠阻尼:吸够了水,叶子弹起来再晃两下
      const rest = this.wet.value > 0.45 ? 0 : 1;
      this.lift -= (52 * (this.thirst.value - rest) + 5 * this.lift) * dt;
      this.thirst.value += this.lift * dt;
      this.fall(dt);
    }
    this.draw();
  }

  private pour(t: number, dt: number): void {
    if (t >= GONE) {
      this.finish();
      return;
    }
    this.clock = t;
    if (t < 0) return;
    const { can } = this;
    const near = MathUtils.smootherstep(t, 0, ARRIVED) * (1 - MathUtils.smootherstep(t, UPRIGHT, GONE));
    const tilt = MathUtils.smootherstep(t, ARRIVED, TILTED) * (1 - MathUtils.smootherstep(t, POURED, UPRIGHT));
    can.visible = true;
    can.position.copy(this.hold).addScaledVector(this.away, 1 - near);
    // 端着壶的手不会一动不动
    can.position.x += Math.sin(t * 2.7) * 0.012 * tilt;
    can.position.y += Math.sin(t * 1.9) * 0.004;
    can.rotation.z = -TILT * tilt + Math.sin(t * 4.3) * 0.018 * tilt;
    can.scale.setScalar(Math.max(0.001, Math.min(1, near * 1.8)));
    can.updateMatrix();
    if (t >= POURED) this.enter("full");
    if (tilt < 0.8) return;
    this.debt += RATE * dt;
    rose.copy(ROSE).applyMatrix4(can.matrix);
    for (; this.debt >= 1; this.debt--) {
      if (this.drops.length >= DROPS) continue;
      this.drops.push({
        at: new Vector3(rose.x + MathUtils.randFloatSpread(0.03), rose.y + MathUtils.randFloatSpread(0.016), rose.z),
        velocity: new Vector3(-SIDE.x * SPEED + MathUtils.randFloatSpread(0.07), -0.08, -SIDE.z * SPEED + MathUtils.randFloatSpread(0.07)),
        size: 0.0036 + Math.random() * 0.0016,
        splash: false,
      });
    }
  }

  private fall(dt: number): void {
    const born: Drop[] = [];
    this.drops = this.drops.filter((drop) => {
      drop.velocity.y -= GRAVITY * dt;
      drop.at.addScaledVector(drop.velocity, dt);
      if (drop.at.y > POT.soil) return true;
      if (drop.splash) return false;
      this.wet.value = Math.min(1, this.wet.value + 1 / SOAK);
      if (Math.random() < 0.6)
        born.push({
          at: drop.at.clone().setY(POT.soil + 0.002),
          velocity: new Vector3(MathUtils.randFloatSpread(0.24), 0.34 + Math.random() * 0.24, MathUtils.randFloatSpread(0.24)),
          size: 0.0026,
          splash: true,
        });
      return false;
    });
    this.drops.push(...born.slice(0, DROPS - this.drops.length));
  }

  private draw(): void {
    this.water.count = this.drops.length;
    if (this.drops.length === 0) return;
    this.drops.forEach(({ at, velocity, size }, i) => {
      const speed = velocity.length();
      turn.setFromUnitVectors(UP, direction.copy(velocity).divideScalar(speed || 1));
      // 越快拉得越长:连起来是一缕水丝
      matrix.compose(at, turn, scale.set(size, size * (1 + speed * 4.5), size));
      this.water.setMatrixAt(i, matrix);
    });
    this.water.instanceMatrix.needsUpdate = true;
  }

  dispose(): void {
    for (const mesh of [this.can, this.water]) {
      mesh.geometry.dispose();
      (mesh.material as MeshStandardMaterial | MeshBasicMaterial).dispose();
    }
    this.water.dispose();
  }
}
