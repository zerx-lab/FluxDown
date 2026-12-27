/** 墙上的点阵屏:30 天提交柱状图,指到哪天就亮出那天的日期与次数。每颗灯珠对应数据纹理里的一个像素。 */
import { DataTexture, Mesh, NearestFilter, PlaneGeometry, ShaderMaterial, type Vector3 } from "three";
import { ROOM_WINDOW_DAYS, type RoomFrame } from "@/lib/room";
import type { Shared } from "./shading";
import { BOARD } from "./space";

export const LEDS = { w: 93, h: 24 } as const;
/** 每天占 3 列,其中 2 列发光 */
const PITCH = 3;
const LEFT = 2;
const DAY = 86_400_000;
const BLUE = [70, 130, 255] as const;
const WHITE = [205, 222, 255] as const;
const AMBER = [255, 150, 40] as const;

/** 3×5 点阵字,每个数字一行五位 */
const GLYPHS: Record<string, readonly number[]> = {
  "0": [7, 5, 5, 5, 7],
  "1": [2, 6, 2, 2, 7],
  "2": [7, 1, 7, 4, 7],
  "3": [7, 1, 3, 1, 7],
  "4": [5, 5, 7, 1, 1],
  "5": [7, 4, 7, 1, 7],
  "6": [7, 4, 7, 5, 7],
  "7": [7, 1, 1, 2, 2],
  "8": [7, 5, 7, 5, 7],
  "9": [7, 5, 7, 1, 7],
  "/": [1, 1, 2, 4, 4],
  ":": [0, 2, 0, 2, 0],
  "+": [0, 2, 7, 2, 0],
};

export class Board {
  readonly mesh: Mesh;
  private readonly texture: DataTexture;
  private readonly pixels = new Uint8Array(LEDS.w * LEDS.h * 4);
  private readonly material: ShaderMaterial;
  private frame: RoomFrame | null = null;
  private hovered: number | null = null;

  constructor(shared: Shared) {
    this.texture = new DataTexture(this.pixels, LEDS.w, LEDS.h);
    this.texture.magFilter = this.texture.minFilter = NearestFilter;
    this.material = new ShaderMaterial({
      uniforms: { uLeds: { value: this.texture }, uTime: shared.uTime, uPower: { value: 1 } },
      vertexShader: "varying vec2 vUv; void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }",
      fragmentShader: /* glsl */ `
        uniform sampler2D uLeds;
        uniform float uPower;
        varying vec2 vUv;
        void main() {
          vec2 grid = vUv * vec2(${LEDS.w}.0, ${LEDS.h}.0);
          vec3 led = texture2D(uLeds, (floor(grid) + 0.5) / vec2(${LEDS.w}.0, ${LEDS.h}.0)).rgb;
          led *= led;
          float d = length(fract(grid) - 0.5);
          float soft = max(fwidth(grid.x), fwidth(grid.y));
          float dot_ = 1.0 - smoothstep(0.34 - soft * 0.5, 0.34 + soft, d);
          // 远处看不清单颗灯珠:退化成平均亮度,避免摩尔纹
          float cover = mix(dot_, 0.36, smoothstep(0.35, 0.9, soft));
          vec3 off = vec3(0.0045, 0.005, 0.0065) * (0.4 + cover);
          gl_FragColor = vec4(off + led * cover * 3.4 * uPower, 1.0);
        }`,
    });
    this.mesh = new Mesh(new PlaneGeometry(BOARD.w, BOARD.h), this.material);
    this.mesh.position.set(BOARD.x, BOARD.y, BOARD.z);
  }

  /** 世界坐标落在第几天;不在柱区内为 null。 */
  dayAt(point: Vector3): number | null {
    const column = ((point.x - BOARD.x) / BOARD.w + 0.5) * LEDS.w - LEFT;
    const day = Math.floor(column / PITCH);
    return day >= 0 && day < ROOM_WINDOW_DAYS ? day : null;
  }

  apply(frame: RoomFrame): void {
    this.frame = frame;
    this.draw();
  }

  hover(day: number | null): void {
    if (day === this.hovered) return;
    this.hovered = day;
    this.draw();
  }

  set power(value: number) {
    this.material.uniforms.uPower.value = value;
  }

  private light(x: number, y: number, [r, g, b]: readonly [number, number, number], level: number): void {
    if (x < 0 || y < 0 || x >= LEDS.w || y >= LEDS.h) return;
    const i = (y * LEDS.w + x) * 4;
    this.pixels[i] = r * level;
    this.pixels[i + 1] = g * level;
    this.pixels[i + 2] = b * level;
    this.pixels[i + 3] = 255;
  }

  private print(text: string, x: number, y: number, color: readonly [number, number, number], level: number): number {
    for (const char of text) {
      const glyph = GLYPHS[char];
      if (glyph) glyph.forEach((row, r) => [4, 2, 1].forEach((bit, c) => row & bit && this.light(x + c, y + 4 - r, color, level)));
      x += glyph ? 4 : 3;
    }
    return x;
  }

  private draw(): void {
    const { frame, hovered } = this;
    if (!frame) return;
    this.pixels.fill(0);
    const { daily, dayIndex, t } = frame;
    const peak = Math.max(1, ...daily);
    const rows = 15;
    daily.forEach((count, day) => {
      const height = count === 0 ? 0 : Math.max(1, Math.round(Math.sqrt(count / peak) * rows));
      const color = day === hovered ? WHITE : day === dayIndex ? AMBER : BLUE;
      const level = hovered === null || hovered === day ? 1 : 0.45;
      for (let c = 0; c < PITCH - 1; c++) {
        const x = LEFT + day * PITCH + c;
        this.light(x, 1, color, 0.32 * level);
        for (let y = 0; y < height; y++) this.light(x, 1 + y, color, (0.45 + (0.55 * (y + 1)) / height) * level);
      }
    });
    const shown = hovered ?? dayIndex;
    // 以北京时间取日期:先平移 8 小时再按 UTC 读
    const date = new Date(t + 8 * 3_600_000 + (shown - dayIndex) * DAY);
    const label = `${String(date.getUTCMonth() + 1).padStart(2, "0")}/${String(date.getUTCDate()).padStart(2, "0")}`;
    this.print(label, LEFT, 18, hovered === null ? BLUE : WHITE, 0.8);
    const count = `+${daily[shown]}`;
    this.print(count, LEDS.w - LEFT - count.length * 4 + 1, 18, shown === dayIndex ? AMBER : WHITE, 1);
    this.texture.needsUpdate = true;
  }

  dispose(): void {
    this.mesh.geometry.dispose();
    this.material.dispose();
    this.texture.dispose();
  }
}
