/**
 * 灯光。五组光各有开关与亮度,同时驱动三处:烘焙表面的通道权重、给会动的东西用的实时聚光灯、环境探针。
 * 探针只在灯光变化时重拍;人和猫不进探针。
 */
import { Color, PMREMGenerator, Scene, SpotLight, Vector3, type Object3D, type WebGLRenderTarget, type WebGLRenderer } from "three";
import type { Shared } from "./shading";
import { LAMP_AIM, LAMP_BULB, MONITOR, PENDANT, WINDOW } from "./space";

export type LightName = "lamp" | "pendant" | "window" | "screen" | "strip";

const NAMES: readonly LightName[] = ["lamp", "pendant", "window", "screen", "strip"];
/** 整体曝光基准:让烘焙结果落在色调映射的中段 */
const GAIN = 1.45;
const PROBE_SLOW = 0.55;
const PROBE_EVERY = 0.12;

/** 灯带可选的颜色 */
export const STRIP_COLORS: readonly (readonly [number, number, number])[] = [
  [0.02, 0.62, 1],
  [0.62, 0.08, 1],
  [1, 0.12, 0.16],
  [1, 0.42, 0.06],
  [0.08, 0.9, 0.42],
];

interface Channel {
  level: number;
  target: number;
  /** 每秒趋近速度 */
  rate: number;
  color: Color;
}

export class Lighting {
  readonly channels: Record<LightName, Channel>;
  readonly lamp: SpotLight;
  readonly pendant: SpotLight;
  private readonly window: SpotLight;
  readonly screen: SpotLight;
  private readonly pmrem: PMREMGenerator;
  private probe: WebGLRenderTarget | null = null;
  private stale = true;
  private sinceProbe = 1;

  constructor(
    private readonly renderer: WebGLRenderer,
    private readonly scene: Scene,
    private readonly shared: Shared,
    shadowSize: number,
  ) {
    const channel = (r: number, g: number, b: number, rate = 7): Channel => ({ level: 0, target: 0, rate, color: new Color().setRGB(r, g, b) });
    this.channels = {
      // 冷暖对撞:橙色台灯压着青蓝屏光,整屋的底色是窗外霓虹的紫
      lamp: channel(1, 0.52, 0.2, 16),
      pendant: channel(0.8, 0.5, 1, 5),
      window: channel(0.36, 0.42, 1),
      screen: channel(0.35, 0.82, 1, 9),
      strip: channel(...STRIP_COLORS[0]),
    };

    // 顺序即着色器里的下标:台灯、吊灯(带阴影)、窗、屏幕
    this.lamp = new SpotLight(0xffffff, 0, 6, 1.12, 0.6, 2);
    this.lamp.position.copy(LAMP_BULB);
    this.lamp.target.position.copy(LAMP_AIM);
    this.pendant = new SpotLight(0xffffff, 0, 7, 1.2, 0.8, 2);
    this.pendant.position.copy(PENDANT);
    this.pendant.target.position.set(PENDANT.x, 0, PENDANT.z);
    for (const light of [this.lamp, this.pendant]) {
      light.castShadow = true;
      light.shadow.mapSize.setScalar(shadowSize);
      light.shadow.camera.near = 0.12;
      light.shadow.camera.far = 5;
      light.shadow.bias = -0.0012;
      light.shadow.normalBias = 0.012;
      light.shadow.radius = 5;
    }
    this.window = new SpotLight(0xffffff, 0, 9, 1.25, 1, 1.4);
    this.window.position.set(WINDOW.x - 0.5, 1.75, (WINDOW.z0 + WINDOW.z1) / 2);
    this.window.target.position.set(0, 0.7, -0.4);
    this.screen = new SpotLight(0xffffff, 0, 3.5, 1.25, 1, 1.7);
    this.aimScreen();
    for (const light of [this.lamp, this.pendant, this.window, this.screen]) scene.add(light, light.target);

    this.pmrem = new PMREMGenerator(renderer);
  }

  /** 屏幕光回到显示器上 */
  aimScreen(): void {
    this.screen.position.set(MONITOR.x, MONITOR.y + 0.02, MONITOR.z - 0.12);
    this.screen.target.position.set(MONITOR.x, MONITOR.y - 0.12, 0);
  }

  set(name: LightName, target: number, instant = false): void {
    const channel = this.channels[name];
    channel.target = target;
    if (instant) channel.level = target;
    this.stale = true;
  }

  tint(name: LightName, [r, g, b]: readonly [number, number, number]): void {
    this.channels[name].color.setRGB(r, g, b);
    this.stale = true;
  }

  /** 返回是否仍有灯在渐变。 */
  update(dt: number, still: boolean): boolean {
    let moving = false;
    for (const name of NAMES) {
      const channel = this.channels[name];
      if (channel.level === channel.target) continue;
      channel.level += (channel.target - channel.level) * (still ? 1 : 1 - Math.exp(-dt * channel.rate));
      if (Math.abs(channel.level - channel.target) < 0.004) channel.level = channel.target;
      else moving = true;
      this.stale = true;
    }
    const { lamp, pendant, window, screen, strip } = this.channels;
    const { uLamp, uPendant, uWindow, uScreen, uStrip } = this.shared;
    uLamp.value.copy(lamp.color).multiplyScalar(lamp.level * GAIN);
    uPendant.value.copy(pendant.color).multiplyScalar(pendant.level * GAIN);
    uWindow.value.copy(window.color).multiplyScalar(window.level * GAIN);
    uScreen.value.copy(screen.color).multiplyScalar(screen.level * GAIN);
    uStrip.value.copy(strip.color).multiplyScalar(strip.level * GAIN);

    this.lamp.color.copy(lamp.color);
    this.lamp.intensity = lamp.level * 9;
    this.pendant.color.copy(pendant.color);
    this.pendant.intensity = pendant.level * 11;
    this.window.color.copy(window.color);
    this.window.intensity = window.level * 8;
    this.screen.color.copy(screen.color);
    this.screen.intensity = screen.level * 1.7;
    // 静止时灯光一步到位,之后只画几帧:不等间隔,否则反光停在变化之前
    this.sinceProbe = still ? Number.POSITIVE_INFINITY : this.sinceProbe + dt;
    return moving;
  }

  /** 光在长时间连续变化(拉窗帘):探针少拍几次,省下的时间留给动画 */
  gradual = false;

  /** 灯光变过就重拍环境探针;`hidden` 里的物体不入镜。 */
  capture(hidden: readonly Object3D[]): void {
    if (!this.stale || this.sinceProbe < (this.gradual ? PROBE_SLOW : PROBE_EVERY)) return;
    this.stale = false;
    this.sinceProbe = 0;
    const shown = hidden.filter((object) => object.visible);
    for (const object of shown) object.visible = false;
    const shadows = this.renderer.shadowMap.autoUpdate;
    this.renderer.shadowMap.autoUpdate = false;
    const next = this.pmrem.fromScene(this.scene, 0, 0.05, 40, { size: 128, position: this.shared.uProbe.value as Vector3 });
    this.renderer.shadowMap.autoUpdate = shadows;
    for (const object of shown) object.visible = true;
    this.scene.environment = next.texture;
    this.probe?.dispose();
    this.probe = next;
  }

  dispose(): void {
    this.probe?.dispose();
    this.pmrem.dispose();
    this.lamp.dispose();
    this.pendant.dispose();
    this.window.dispose();
    this.screen.dispose();
  }
}
