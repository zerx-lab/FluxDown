/** 访客的眼睛:站在屋里某个位置四处看。换位置是走过去,不是切镜头。 */
import { MathUtils, PerspectiveCamera, Vector3 } from "three";
import { CHAIR, MONITOR, SPOTS, type Spot, type SpotName } from "./space";

/** 窄屏至少保留的水平视角(度) */
const MIN_HORIZONTAL = 46;
const MAX_FOV = 82;
/** 走到新位置的最短时长(秒) */
const WALK = 1.5;
/** 转身的角速度上限(弧度/秒,约 200°):转得多就走得久一点,画面不会甩 */
const MAX_TURN = 3.5;
/** 缓动曲线最陡处的斜率 */
const STEEPEST = 1.875;

/** 走动时与转椅中心至少隔开的水平距离(米):离他的头太近,头和上身会被藏掉 */
const DETOUR = 0.6;
/** 竖屏坐在他位置上:先放宽视角到 `fov`,再往后挪到 `back`;再退就离他的头超过 0.45 米,头会冒出来 */
const SEAT = { fov: 78, back: -0.89 } as const;
/** 主屏两侧弯向人,比中间靠前(米) */
const SCREEN_FRONT = MONITOR.z + 0.017;

/** 折到 ±π:总从近的一边转过去 */
const wrap = (angle: number): number => MathUtils.euclideanModulo(angle + Math.PI, Math.PI * 2) - Math.PI;
/** 从 `at` 望向 `look` 的左右、上下角度 */
const yawTo = (at: Vector3, look: Vector3): number => Math.atan2(at.x - look.x, at.z - look.z);
const pitchTo = (at: Vector3, look: Vector3): number => Math.atan2(look.y - at.y, Math.hypot(look.x - at.x, look.z - at.z));

export class Eye {
  readonly camera = new PerspectiveCamera(44, 1, 0.04, 60);
  spot: SpotName = "room";
  /** 当前站位的原始数据,与按画面比例调整后的结果 */
  private base: Spot = SPOTS.room;
  private to: Spot = SPOTS.room;
  /** 走到新位置的进度 0..1,与全程时长(秒) */
  private walk = 1;
  private duration = WALK;
  /** 相对该位置正前方的转头角度 */
  private readonly turn = { yaw: 0, pitch: 0 };
  private readonly goal = { yaw: 0, pitch: 0, zoom: 1 };
  private readonly glance = { x: 0, y: 0 };
  private readonly glanceGoal = { x: 0, y: 0 };
  private zoom = 1;
  private time = 0;
  /** 当前亮度倍数,缓慢追向所在位置的 `Spot.gain` */
  gain = 1;
  /** 站位与朝向,不含光标带来的偏头和呼吸:换位置时从这里接着走,不会跳一下 */
  private readonly at = new Vector3();
  private readonly heading = { yaw: 0, pitch: 0 };
  /** 出发时的状态;`swing` 是要转过的左右角度 */
  private readonly start = { at: new Vector3(), yaw: 0, pitch: 0, swing: 0, fov: 44 };
  /** 绕开他的弧线:水平方向 [x, z] 与弯曲程度,0 为直走 */
  private readonly arc = { x: 0, z: 0, bend: 0 };

  constructor() {
    this.camera.rotation.order = "YXZ";
  }

  /** 走到某处;`override` 用于跟随会动的目标(猫)。 */
  go(name: SpotName, override?: Spot): void {
    if (name === this.spot && !override && this.walk === 1) {
      Object.assign(this.goal, { yaw: 0, pitch: 0, zoom: 1 });
      return;
    }
    const { start, heading } = this;
    start.at.copy(this.at);
    start.yaw = heading.yaw;
    start.pitch = heading.pitch;
    // 每帧还会乘一次 zoom,这里先除掉
    start.fov = this.camera.fov / this.zoom;
    const seated = name === "seat" || this.spot === "seat";
    this.base = override ?? SPOTS[name];
    this.to = this.fit(name, this.base);
    this.spot = name;
    this.walk = 0;
    this.arc.bend = 0;
    if (!seated) this.detour();
    // 插值角度而不是注视点:注视点会从身边掠过,镜头跟着猛甩
    start.swing = wrap(yawTo(this.to.at, this.to.look) - start.yaw);
    const angle = Math.hypot(start.swing, pitchTo(this.to.at, this.to.look) - start.pitch);
    this.duration = Math.max(WALK, (angle * STEEPEST) / MAX_TURN);
    Object.assign(this.turn, { yaw: 0, pitch: 0 });
    Object.assign(this.goal, { yaw: 0, pitch: 0, zoom: 1 });
  }

  rotate(yaw: number, pitch: number): void {
    const { to, goal } = this;
    goal.yaw = to.yaw >= Math.PI ? goal.yaw + yaw : MathUtils.clamp(goal.yaw + yaw, -to.yaw, to.yaw);
    goal.pitch = MathUtils.clamp(goal.pitch + pitch, -to.pitch, to.pitch);
  }

  lean(factor: number): void {
    this.goal.zoom = MathUtils.clamp(this.goal.zoom * factor, 0.42, 1.15);
  }

  /** 光标偏离画面中心时头微微跟过去。 */
  peek(x: number, y: number): void {
    this.glanceGoal.x = x;
    this.glanceGoal.y = y;
  }

  /** 所在位置注视点的距离,供对焦 */
  get reach(): number {
    return this.to.at.distanceTo(this.to.look);
  }

  /** 正在去或已经站着的位置 */
  get destination(): Vector3 {
    return this.to.at;
  }

  /** 视线慢慢跟住会动的目标;只改本次站位自己的注视点。 */
  follow(target: Vector3, dt: number): void {
    this.to.look.lerp(target, 1 - Math.exp(-dt * 2.5));
  }

  get travelling(): boolean {
    return this.walk < 1;
  }

  /** 按画面比例调整站位。竖屏坐在他位置上时对准主屏,让每一行都看得全。 */
  private fit(name: SpotName, spot: Spot): Spot {
    const { aspect } = this.camera;
    if (name !== "seat" || aspect >= 1) {
      const wide = MathUtils.radToDeg(2 * Math.atan(Math.tan(MathUtils.degToRad(MIN_HORIZONTAL / 2)) / aspect));
      return { ...spot, fov: Math.min(MAX_FOV, Math.max(spot.fov, wide)) };
    }
    // 屏幕半宽加 4% 屏宽的边,换算成画面的半高
    const tall = (MONITOR.w * 0.54) / aspect;
    const fov = MathUtils.clamp(MathUtils.radToDeg(2 * Math.atan(tall / (spot.at.z - SCREEN_FRONT))), spot.fov, SEAT.fov);
    const z = MathUtils.clamp(SCREEN_FRONT + tall / Math.tan(MathUtils.degToRad(SEAT.fov / 2)), spot.at.z, SEAT.back);
    // 仍放不下就往左偏:行首和提示符比行尾要紧
    const half = (z - SCREEN_FRONT) * Math.tan(MathUtils.degToRad(fov / 2)) * aspect;
    const x = MONITOR.x - Math.max(0, MONITOR.w / 2 + 0.01 - half);
    return { ...spot, at: new Vector3(spot.at.x, spot.at.y, z), look: new Vector3(x, MONITOR.y, MONITOR.z), fov };
  }

  /** 直走会贴着他的头过去时,往屋子中间一侧绕开(另一侧是桌子)。 */
  private detour(): void {
    const { start, to, arc } = this;
    const dx = to.at.x - start.at.x;
    const dz = to.at.z - start.at.z;
    const length = Math.hypot(dx, dz);
    if (length < 1e-3) return;
    const flip = dx < 0 ? -1 : 1;
    arc.x = (-dz / length) * flip;
    arc.z = (dx / length) * flip;
    const fromX = start.at.x - CHAIR.x;
    const fromZ = start.at.z - CHAIR.z;
    // 直线相对椅子的有向距离,与最近处离起点多远
    const aside = fromX * arc.x + fromZ * arc.z;
    const nearest = -(fromX * dx + fromZ * dz) / length;
    const clear = Math.min(DETOUR, Math.hypot(fromX, fromZ), Math.hypot(to.at.x - CHAIR.x, to.at.z - CHAIR.z));
    if (Math.hypot(aside, nearest - MathUtils.clamp(nearest, 0, length)) >= clear) return;
    for (let i = 1; i < 32; i++) {
      const k = i / 32;
      const along = k * length - nearest;
      if (Math.abs(along) < clear) arc.bend = Math.max(arc.bend, (Math.sqrt(clear ** 2 - along ** 2) - aside) / (2 * k * (1 - k)));
    }
    // 起点就贴着椅子时不求完全让开,免得绕出一个大圈
    arc.bend = Math.min(arc.bend, 2);
  }

  /** 返回镜头是否还在动。 */
  update(dt: number, still: boolean): boolean {
    const { camera, turn, goal, glance, glanceGoal, to, start, heading, arc } = this;
    this.time += dt;
    const ease = still ? 1 : 1 - Math.exp(-dt * 9);
    this.walk = still ? 1 : Math.min(1, this.walk + dt / this.duration);
    turn.yaw += (goal.yaw - turn.yaw) * ease;
    turn.pitch += (goal.pitch - turn.pitch) * ease;
    this.zoom += (goal.zoom - this.zoom) * ease;
    this.gain += (to.gain - this.gain) * (still ? 1 : 1 - Math.exp(-dt * 1.8));
    const drift = still ? 1 : 1 - Math.exp(-dt * 3);
    glance.x += ((still ? 0 : glanceGoal.x) - glance.x) * drift;
    glance.y += ((still ? 0 : glanceGoal.y) - glance.y) * drift;

    const s = this.walk;
    const k = s * s * s * (s * (s * 6 - 15) + 10);
    const breath = still ? 0 : 1;
    const swayX = glance.x * 0.05;
    const swayY = glance.y * 0.025 + Math.sin(this.time * 0.9) * 0.0022 * breath;
    // 终点的朝向从偏头后的位置算:头动了,眼睛仍盯着同一点
    camera.position.set(to.at.x + swayX, to.at.y + swayY, to.at.z);
    // 注视点会动(猫):接着上一帧的转向累加,不会中途换边
    start.swing += wrap(yawTo(camera.position, to.look) - start.yaw - start.swing);
    heading.yaw = start.yaw + start.swing * k + turn.yaw;
    heading.pitch = MathUtils.lerp(start.pitch, pitchTo(camera.position, to.look), k) + turn.pitch;
    if (s === 1) this.at.copy(to.at);
    else {
      this.at.lerpVectors(start.at, to.at, k);
      const out = 2 * k * (1 - k) * arc.bend;
      this.at.x += arc.x * out;
      this.at.z += arc.z * out;
      // 走动时有一点起伏
      this.at.y += Math.sin(k * Math.PI * 4) * 0.012 * Math.sin(k * Math.PI);
    }
    camera.position.set(this.at.x + swayX, this.at.y + swayY, this.at.z);
    camera.rotation.set(
      MathUtils.clamp(heading.pitch + glance.y * 0.03 + Math.sin(this.time * 0.55) * 0.0009 * breath, -1.35, 1.35),
      heading.yaw - glance.x * 0.045 + Math.sin(this.time * 0.37) * 0.0012 * breath,
      0,
    );
    camera.fov = MathUtils.lerp(start.fov, to.fov, k) * this.zoom;
    camera.updateProjectionMatrix();
    camera.updateMatrixWorld();
    return s < 1 || Math.abs(goal.yaw - turn.yaw) + Math.abs(goal.pitch - turn.pitch) + Math.abs(goal.zoom - this.zoom) > 0.001;
  }

  reset(aspect: number): void {
    this.camera.aspect = aspect;
    this.to = this.fit(this.spot, this.base);
    this.camera.updateProjectionMatrix();
  }
}
