/**
 * 窗:玻璃、窗外、雨、星星和窗帘。
 *
 * - 窗外按视线方向取景(无穷远),走动时远处楼群不会跟着平移;江面是天际线的倒影。
 * - 一颗星就是一个 GitHub star:顶点着色器把星星的方向投到玻璃平面上,只画落在窗框里的。
 * - 雨量 = 过去 24 小时新报的 bug。雨滴折射窗外,玻璃同时映出屋里的灯。
 */
import {
  AdditiveBlending,
  BufferAttribute,
  BufferGeometry,
  MathUtils,
  Mesh,
  PlaneGeometry,
  Points,
  ShaderMaterial,
  type Object3D,
  type Texture,
} from "three";
import type { Tile } from "./assets";
import { Swing } from "./swing";
import { GLSL_ROOM, lit, tiled, type Shared } from "./shading";
import { WINDOW, hash } from "./space";

/** 窗外贴图覆盖的方位角与俯仰角(弧度):照片约 167° × 67°,缩到这里等于把楼群推远;纵向略拉长,楼更挺拔 */
const SPAN = 1.95;
const RISE = 0.84;
/** 江岸线的俯仰角 */
const SHORE = -0.105;
/** 贴图中央对着的方位(从 -x 转向 -z):开场机位正好把东方明珠到上海中心框进窗里 */
const FACING = -0.2;
const MAX_STARS = 60_000;

const CITY = /* glsl */ `
  uniform sampler2D uCity;
  uniform float uDusk;
  vec3 citySample(float azimuth, float elevation) {
    vec2 uv = vec2((azimuth - ${FACING.toFixed(3)}) / ${SPAN.toFixed(3)} + 0.5, 1.0 - elevation / ${RISE.toFixed(3)});
    // 两侧镜像延展,转头看到边缘时不穿帮
    uv.x = 1.0 - abs(1.0 - mod(uv.x, 2.0));
    return texture2D(uCity, vec2(uv.x, clamp(uv.y, 0.002, 0.998))).rgb;
  }
  vec3 city(vec3 dir, float time) {
    float azimuth = atan(-dir.z, -dir.x);
    float elevation = asin(clamp(dir.y, -1.0, 1.0)) - ${SHORE.toFixed(3)};
    vec3 c;
    if (elevation > 0.0) {
      c = citySample(azimuth, elevation);
      // 楼灯比照片能记录的亮得多,拉开高光才有辉光
      float peak = max(c.r, max(c.g, c.b));
      c *= 0.16 + 2.6 * peak * peak * peak;
      c = mix(c, c + vec3(0.05, 0.1, 0.22) * smoothstep(0.0, 0.5, elevation), uDusk);
    } else {
      float depth = -elevation;
      float ripple = sin(depth * 900.0 / (1.0 + depth * 30.0) + time * 1.3) * 0.004 + sin(azimuth * 160.0 + depth * 240.0 - time * 0.9) * 0.003;
      c = citySample(azimuth + ripple, depth * 1.25 + 0.004);
      float peak = max(c.r, max(c.g, c.b));
      c *= (0.24 + 2.0 * peak * peak) * exp(-depth * 5.0);
    }
    return c;
  }
`;

const GLASS_FRAGMENT = /* glsl */ `
  #define ENVMAP_LOD 3.0
  varying vec3 vWorld;
  uniform float uTime, uRain, uSharp;
  uniform vec3 uProbe;
  uniform samplerCube uRoom;
  uniform float uRoomOn;
  ${GLSL_ROOM}
  ${CITY}

  float rand(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }

  /** 玻璃上的水珠:返回 xy = 珠内坐标,z = 覆盖度(边缘按像素宽度柔化) */
  vec3 beads(vec2 p, float cell, float t, float amount, float pixel) {
    vec2 g = p / cell;
    vec2 id = floor(g);
    float r = rand(id);
    if (r > amount) return vec3(0.0);
    vec2 c = vec2(rand(id + 3.1), rand(id + 7.7)) * 0.4 + 0.3;
    float life = fract(t * (0.04 + 0.05 * rand(id + 1.3)) + r * 9.0);
    float radius = (0.07 + 0.13 * rand(id + 5.5)) * smoothstep(0.0, 0.1, life) * (1.0 - smoothstep(0.75, 1.0, life));
    vec2 d = fract(g) - c;
    d.y *= 0.8;
    float soft = pixel / cell;
    return vec3(d / max(radius, 1e-3), 1.0 - smoothstep(radius - soft, radius + soft, length(d))) * step(soft, radius);
  }
  /** 窗外的雨丝:斜着落下的细线 */
  float streaks(vec2 p, float density, float speed, float amount, float pixel) {
    p.x += p.y * 0.1;
    float column = floor(p.x * density);
    float r = rand(vec2(column, density));
    float along = p.y * 0.9 + uTime * speed * (0.8 + 0.4 * r) + r * 17.0;
    float drop = rand(vec2(column, floor(along)));
    if (drop > amount) return 0.0;
    float at = fract(along);
    float line = 1.0 - smoothstep(0.0, pixel * density * 1.2, abs(fract(p.x * density) - 0.5));
    return line * smoothstep(0.3, 0.42, at) * (1.0 - smoothstep(0.42, 0.62, at));
  }
  /** 沿玻璃滑落的水珠,身后留一道水痕 */
  vec3 runner(vec2 p, float t, float amount) {
    float cell = 0.075;
    float column = floor(p.x / cell);
    float r = rand(vec2(column, 4.2));
    if (r > amount) return vec3(0.0);
    float period = 5.0 + 9.0 * rand(vec2(column, 8.8));
    float clock = t / period + r * 7.0;
    float cycle = floor(clock);
    float s = fract(clock);
    // 走走停停
    float fall = s + 0.05 * sin(s * 21.0 + r * 20.0) * (1.0 - s);
    float y = 1.85 - fall * 2.1;
    float x = (0.3 + 0.4 * rand(vec2(column, cycle))) * cell + 0.006 * sin(p.y * 24.0 + r * 30.0);
    vec2 d = vec2(p.x - column * cell - x, p.y - y);
    float size = 0.0055 + 0.004 * r;
    float k = length(d * vec2(1.0, 0.7)) / size;
    if (k < 1.0) return vec3(d / size * 0.9, 1.0 - k * k * k);
    float tail = smoothstep(0.0, 0.03, d.y) * (1.0 - smoothstep(0.1, 0.55, d.y));
    float width = abs(d.x) / (size * 0.55);
    return width < 1.0 && tail > 0.0 ? vec3(d.x / size * 0.7, 0.0, (1.0 - width) * tail * 0.6) : vec3(0.0);
  }

  void main() {
    vec3 view = normalize(vWorld - cameraPosition);
    vec2 p = vec2(vWorld.z, vWorld.y - ${WINDOW.y0.toFixed(2)});
    vec3 drop = vec3(0.0);
    vec3 c = city(view, uTime);
    if (uRain > 0.0) {
      // 一个像素对应玻璃上的多少米:线条与水珠按它抗锯齿
      float pixel = max(length(fwidth(p)) * 0.7, 1e-5);
      // 雨幕让远处发灰
      c = mix(c, vec3(0.03, 0.04, 0.09), 0.2 * uRain);
      c += vec3(0.16, 0.24, 0.42) * (streaks(p, 34.0, 1.5, uRain * 0.6, pixel) * 0.5 + streaks(p + 5.0, 15.0, 2.3, uRain * 0.45, pixel) * 0.8);
      drop = beads(p, 0.046, uTime, uRain * 0.55, pixel);
      vec3 run = runner(p, uTime, uRain * 0.8);
      if (run.z > drop.z) drop = run;
      drop.z *= uSharp;
      if (drop.z > 0.0) {
        // 画法:珠内是倒过来的一小块夜景,上沿压暗,左下一点高光
        vec3 inside = city(normalize(view + vec3(0.0, drop.y, drop.x) * -0.16), uTime) * 1.15 + vec3(0.02, 0.05, 0.12);
        inside *= 0.72 + 0.28 * step(drop.y, 0.35);
        inside += vec3(0.5, 0.75, 1.0) * (1.0 - smoothstep(0.2, 0.3, length(drop.xy - vec2(-0.35, 0.42))));
        c = mix(c, inside, drop.z);
      }
    }
    if (uRoomOn > 0.5) {
      vec2 tilt = drop.xy * drop.z * 0.4;
      vec3 mirror = reflect(view, normalize(vec3(1.0, tilt.y, tilt.x)));
      float fresnel = 0.05 + 0.6 * pow(1.0 - abs(view.x), 5.0);
      c += textureLod(uRoom, roomDirection(vWorld, mirror, uProbe), ENVMAP_LOD * 0.2).rgb * fresnel;
    }
    gl_FragColor = vec4(c, 1.0);
  }
`;

const STAR_VERTEX = /* glsl */ `
  attribute vec3 aSeed;
  uniform float uTime, uScale, uFresh;
  varying float vGlow;
  void main() {
    // aSeed.xy = 方位、俯仰,z = 亮度
    float ce = cos(aSeed.y);
    vec3 dir = vec3(-cos(aSeed.x) * ce, sin(aSeed.y), -sin(aSeed.x) * ce);
    float reach = (${(WINDOW.x + 0.004).toFixed(4)} - cameraPosition.x) / dir.x;
    vec3 at = cameraPosition + dir * reach;
    bool seen = reach > 0.0 && at.z > ${WINDOW.z0.toFixed(2)} && at.z < ${WINDOW.z1.toFixed(2)} && at.y > ${WINDOW.y0.toFixed(2)} && at.y < ${WINDOW.y1.toFixed(2)};
    float index = float(gl_VertexID);
    vGlow = aSeed.z * (0.7 + 0.3 * sin(uTime * (0.6 + aSeed.z) + index));
    // 刚点上的那几颗先亮一阵
    vGlow += uFresh > 0.0 && index < 8.0 ? uFresh * 3.0 : 0.0;
    gl_Position = seen ? projectionMatrix * viewMatrix * vec4(at, 1.0) : vec4(2.0, 2.0, 2.0, 1.0);
    gl_PointSize = uScale * (1.1 + 1.9 * vGlow);
  }
`;

/** 窗帘从一头拉到另一头的秒数 */
const PULL_SECONDS = 2.2;
/** 合上时每片越过窗中线多少米 */
const OVERLAP = 0.2;

export class WindowView {
  readonly group: Object3D[] = [];
  private readonly glass: ShaderMaterial;
  private readonly starMaterial: ShaderMaterial;
  private readonly stars: Points;
  private rain = 0;
  private rainTarget = 0;
  private count = 0;
  /** 0 = 全开,1 = 合上;拉动过程中连续变化 */
  closed = 0;
  closedTarget = 0;
  private readonly uClosed = { value: 0 };
  /** 拉绳走过的行程,匀速;`closed` 由它缓入缓出得来 */
  private travel = 0;
  private readonly uSway = new Swing(3.2, 1.1);
  /** 下摆被带着走的滞后:拉动时拖在后面,停住后荡两下 */
  private readonly uDrag = new Swing(4.6, 1.3);
  readonly pane: Mesh;

  constructor(
    city: Texture,
    private readonly curtains: readonly Mesh[],
    cloth: Tile,
    private readonly shared: Shared,
  ) {
    const width = WINDOW.z1 - WINDOW.z0;
    const height = WINDOW.y1 - WINDOW.y0;
    this.glass = new ShaderMaterial({
      uniforms: { uCity: { value: city }, uTime: shared.uTime, uRain: { value: 0 }, uSharp: { value: 1 }, uDusk: { value: 0 }, uProbe: shared.uProbe, uRoom: { value: null }, uRoomOn: { value: 0 } },
      vertexShader: "varying vec3 vWorld; void main() { vWorld = (modelMatrix * vec4(position, 1.0)).xyz; gl_Position = projectionMatrix * viewMatrix * vec4(vWorld, 1.0); }",
      fragmentShader: GLASS_FRAGMENT,
    });
    this.pane = new Mesh(new PlaneGeometry(width, height).rotateY(Math.PI / 2), this.glass);
    this.pane.position.set(WINDOW.x, (WINDOW.y0 + WINDOW.y1) / 2, (WINDOW.z0 + WINDOW.z1) / 2);

    this.starMaterial = new ShaderMaterial({
      uniforms: { uTime: shared.uTime, uScale: { value: 1 }, uFresh: { value: 0 } },
      vertexShader: STAR_VERTEX,
      fragmentShader: "varying float vGlow; void main() { float d = length(gl_PointCoord - 0.5) * 2.0; float a = max(0.0, 1.0 - d); gl_FragColor = vec4(vec3(0.82, 0.9, 1.0) * a * a * vGlow * 1.6, 1.0); }",
      blending: AdditiveBlending,
      depthWrite: false,
      transparent: true,
    });
    this.stars = new Points(new BufferGeometry(), this.starMaterial);
    this.stars.frustumCulled = false;

    for (const mesh of curtains) this.hang(mesh, cloth);
    this.group.push(this.pane, this.stars);
  }

  /** 窗帘:布料整体拉伸,褶子随之变浅;被手拂过时有一道波。 */
  private hang(mesh: Mesh, cloth: Tile): void {
    const left = mesh.name === "curtain_r";
    mesh.geometry.computeBoundingBox();
    const box = mesh.geometry.boundingBox;
    if (!box) return;
    // 每片帘子固定住靠墙的一侧,向窗中央展开到全宽的一半
    const anchor = left ? box.min.z : box.max.z;
    // 多展开一截让两片在中间搭上:帘边不是直线,刚好够宽会漏一道缝
    const reach = Math.abs((WINDOW.z0 + WINDOW.z1) / 2 - anchor) + OVERLAP;
    const stretch = reach / (box.max.z - box.min.z);
    const material = tiled(cloth, { scale: 2.5, tint: [0.17, 0.19, 0.24], roughness: [0.7, 1], relief: 0.6 });
    material.side = 2;
    mesh.material = lit(material, this.shared, {
      key: `curtain:${left}`,
      roughness: [0.7, 1],
      shade: [0.6, 0.62, 1], rim: 0.15,
      uniforms: { uClosed: this.uClosed, uSway: this.uSway, uDrag: this.uDrag },
      vertexPars: "uniform float uClosed, uSway, uDrag, uTime;",
      vertexBody: /* glsl */ `
        float along = transformed.z - (${anchor.toFixed(4)});
        float loose = clamp((2.46 - transformed.y) / 2.4, 0.0, 1.0);
        transformed.z = ${anchor.toFixed(4)} + along * mix(1.0, ${stretch.toFixed(4)}, uClosed);
        // 展开后褶子变浅
        transformed.x += (${left ? "-2.25" : "-2.285"} - transformed.x) * 0.45 * uClosed + ${left ? "0.022" : "-0.012"} * uClosed;
        // 拉动时下摆落在后面,布面起一道顺着走的波
        float lead = abs(along) / ${(box.max.z - box.min.z).toFixed(4)};
        transformed.z -= ${left ? "1.0" : "-1.0"} * uDrag * 0.17 * loose * sqrt(loose) * lead;
        transformed.x += uDrag * 0.028 * loose * sin(lead * 9.0 - uClosed * 14.0);
        transformed.x += loose * loose * (0.012 * sin(uTime * 0.7 + along * 5.0) + uSway * 0.06 * cos(along * 7.0));`,
    });
    mesh.receiveShadow = true;
    mesh.frustumCulled = false;
  }

  setStars(count: number): void {
    const next = Math.min(MAX_STARS, count);
    if (next === this.count) return;
    if (this.count > 0 && next > this.count) this.starMaterial.uniforms.uFresh.value = 1;
    this.count = next;
    const seeds = new Float32Array(next * 3);
    for (let i = 0; i < next; i++) {
      // 编号从新到旧:新增的 star 总是占前几位,旧的位置不动
      const id = next - i;
      seeds[i * 3] = (hash(id, 1) - 0.5) * 2.4 + 0.3;
      seeds[i * 3 + 1] = 0.06 + hash(id, 2) ** 0.8 * 0.95;
      seeds[i * 3 + 2] = 0.12 + 0.88 * hash(id, 3) ** 9;
    }
    const geometry = new BufferGeometry();
    geometry.setAttribute("position", new BufferAttribute(new Float32Array(next * 3), 3));
    geometry.setAttribute("aSeed", new BufferAttribute(seeds, 3));
    this.stars.geometry.dispose();
    this.stars.geometry = geometry;
  }

  setRain(amount: number, instant: boolean): void {
    this.rainTarget = amount;
    if (instant) this.rain = amount;
  }

  /** 白天窗外是蓝调时刻,不会亮成白昼:整间屋子始终是夜里的样子。 */
  setHour(hour: number): void {
    this.glass.uniforms.uDusk.value = Math.max(0, 1 - Math.abs(hour - 13) / 6.5);
  }

  brush(): void {
    this.uSway.nudge();
  }

  /** 正在拉动 */
  get sliding(): boolean {
    return this.travel !== this.closedTarget;
  }

  get raining(): number {
    return this.rain;
  }

  update(dt: number, still: boolean, pixelScale: number, room: Texture | null): void {
    const before = this.closed;
    const left = this.closedTarget - this.travel;
    this.travel = still ? this.closedTarget : this.travel + Math.sign(left) * Math.min(Math.abs(left), dt / PULL_SECONDS);
    this.closed = MathUtils.smootherstep(this.travel, 0, 1);
    this.uClosed.value = this.closed;
    this.uSway.update(dt, still);
    // 缓入缓出的峰值速度约为平均的 1.9 倍:折算到 -1..1
    this.uDrag.update(dt, still, dt > 0 ? ((this.closed - before) / dt) * (PULL_SECONDS / 1.9) : 0);
    this.rain += (this.rainTarget - this.rain) * (still ? 1 : 1 - Math.exp(-dt * 0.6));
    const { uRain, uRoom, uRoomOn } = this.glass.uniforms;
    uRain.value = this.rain;
    uRoom.value = room;
    uRoomOn.value = room ? 1 : 0;
    this.starMaterial.uniforms.uScale.value = pixelScale;
    this.starMaterial.uniforms.uFresh.value *= Math.exp(-dt * 0.5);
  }

  dispose(): void {
    this.pane.geometry.dispose();
    this.glass.dispose();
    this.stars.geometry.dispose();
    this.starMaterial.dispose();
    for (const { material } of this.curtains) for (const part of [material].flat()) part.dispose();
  }
}
