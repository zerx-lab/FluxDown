/**
 * 随数据变化的物件:PR 纸箱、咖啡杯、贡献者照片、版本海报、挂钟、机箱风扇、纸篓里的纸团,
 * 以及灯带、台灯光束、咖啡热气和激光点这些发光的小件。
 */
import {
  AdditiveBlending,
  BoxGeometry,
  BufferAttribute,
  CanvasTexture,
  CircleGeometry,
  Color,
  CylinderGeometry,
  DoubleSide,
  Group,
  IcosahedronGeometry,
  InstancedBufferAttribute,
  InstancedMesh,
  LatheGeometry,
  Matrix4,
  Mesh,
  MeshBasicMaterial,
  MeshStandardMaterial,
  PlaneGeometry,
  Quaternion,
  SRGBColorSpace,
  ShaderMaterial,
  TorusGeometry,
  Vector2,
  Vector3,
  type BufferGeometry,
  type Material,
} from "three";
import { mergeGeometries } from "three/examples/jsm/utils/BufferGeometryUtils.js";
import { coffeeCups, type RoomFrame, type RoomPayload, type RoomPr } from "@/lib/room";
import type { Model } from "./assets";
import { inMetres } from "./interior";
import { wrap } from "./paper-art";
import { Swing } from "./swing";
import { lit, type Shared } from "./shading";
import { BASKET, CLOCK, DESK, LAMP_HEAD, LAMP_POOL, PC, SHELF_Z, SHELVES, STRIP, hash } from "./space";

const MONO = '"Geist Mono", ui-monospace, Menlo, monospace';
const SANS = '"Geist", system-ui, "PingFang SC", "Noto Sans SC", sans-serif';
export const MAX_BOXES = 14;
const LABEL = { cols: 4, rows: 4, w: 256, h: 160 } as const;
export const PHOTOS = { cols: 4, rows: 4, cell: 128, x: 0.44, y: 1.36, dx: 0.122, dy: 0.15 } as const;
const BALLS = 26;
const FANS = 3;

const matrix = new Matrix4();
const turn = new Quaternion();
const at = new Vector3();
const size = new Vector3();
const UP = new Vector3(0, 1, 0);
const HIDDEN = new Matrix4().makeScale(0, 0, 0);

function sheet(w: number, h: number): { context: CanvasRenderingContext2D; texture: CanvasTexture } {
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  const context = canvas.getContext("2d");
  if (!context) throw new Error("2D canvas unavailable");
  const texture = new CanvasTexture(canvas);
  texture.colorSpace = SRGBColorSpace;
  texture.flipY = false;
  texture.anisotropy = 8;
  return { context, texture };
}

/** 平面朝 +z、贴图不翻转:v 轴朝下。 */
function plate(w: number, h: number): PlaneGeometry {
  const geometry = new PlaneGeometry(w, h);
  const uv = geometry.getAttribute("uv") as BufferAttribute;
  for (let i = 0; i < uv.count; i++) uv.setY(i, 1 - uv.getY(i));
  return geometry;
}

/** 图集实例:每个实例取自己那一格。 */
function atlasMaterial(shared: Shared, texture: CanvasTexture, cols: number, rows: number, key: string): MeshStandardMaterial {
  return lit(new MeshStandardMaterial({ roughness: 0.7 }), shared, {
    key,
    uniforms: { uSheet: { value: texture } },
    vertexPars: "attribute float aCell; varying vec2 vCell;",
    vertexBody: `vCell = (vec2(mod(aCell, ${cols}.0), floor(aCell / ${cols}.0)) + uv) / vec2(${cols}.0, ${rows}.0);`,
    fragmentPars: "uniform sampler2D uSheet; varying vec2 vCell;",
    color: "diffuseColor.rgb = texture2D(uSheet, vCell).rgb;",
  });
}

interface Box {
  pr: RoomPr;
  slot: number;
  home: Vector3;
  scale: number;
  /** 出现 / 离场进度 */
  shown: number;
  gone: boolean;
  lift: number;
}

/** 架子上的位置,从视线高度的层开始放。 */
const BOX_SPOTS: readonly Vector3[] = [1, 0, 2, 3].flatMap((level) => {
  const [y, x0, x1] = SHELVES[level];
  const count = level === 3 ? 5 : 3;
  return Array.from({ length: count }, (_, i) => new Vector3(x0 + ((i + 0.5) / count) * (x1 - x0), y, SHELF_Z));
});

/** 一只箱子就是一个打开的 PR,体积随改动行数。合入或关闭就发走。 */
export class Boxes {
  readonly group = new Group();
  readonly items = new Map<number, Box>();
  private readonly body: InstancedMesh;
  private readonly label: InstancedMesh;
  private readonly art = sheet(LABEL.cols * LABEL.w, LABEL.rows * LABEL.h);
  private readonly free = Array.from({ length: MAX_BOXES }, (_, i) => MAX_BOXES - 1 - i);

  constructor(model: Model, shared: Shared) {
    model.scene.updateMatrixWorld(true);
    let source: Mesh | null = null;
    model.scene.traverse((object) => {
      if (object instanceof Mesh) source = object;
    });
    if (!source) throw new Error("box model is empty");
    const mesh = source as Mesh;
    this.body = new InstancedMesh(inMetres(mesh), lit(mesh.material as MeshStandardMaterial, shared, { key: "carton" }), MAX_BOXES);
    const plane = plate(0.2, 0.125);
    plane.setAttribute("aCell", new InstancedBufferAttribute(Float32Array.from({ length: MAX_BOXES }, (_, i) => i), 1));
    this.label = new InstancedMesh(plane, atlasMaterial(shared, this.art.texture, LABEL.cols, LABEL.rows, "label"), MAX_BOXES);
    for (const mesh_ of [this.body, this.label]) {
      mesh_.castShadow = mesh_.receiveShadow = true;
      mesh_.frustumCulled = false;
      for (let i = 0; i < MAX_BOXES; i++) mesh_.setMatrixAt(i, HIDDEN);
      this.group.add(mesh_);
    }
  }

  apply(frame: RoomFrame, instant: boolean): void {
    const open = new Set(frame.prs.map((pr) => pr.n));
    for (const box of this.items.values()) box.gone = !open.has(box.pr.n);
    for (const pr of frame.prs) {
      if (this.items.has(pr.n)) continue;
      const slot = this.free.pop();
      if (slot === undefined) break;
      const spot = BOX_SPOTS[slot];
      this.items.set(pr.n, { pr, slot, home: spot, scale: Math.min(0.78, 0.5 + Math.log10(1 + pr.lines) * 0.065), shown: instant ? 1 : 0, gone: false, lift: 0 });
      this.draw(slot, pr);
    }
    if (instant) for (const box of this.items.values()) if (box.gone) this.release(box);
  }

  private release(box: Box): void {
    this.body.setMatrixAt(box.slot, HIDDEN);
    this.label.setMatrixAt(box.slot, HIDDEN);
    this.free.push(box.slot);
    this.items.delete(box.pr.n);
  }

  private draw(slot: number, pr: RoomPr): void {
    const { context: c, texture } = this.art;
    const x = (slot % LABEL.cols) * LABEL.w;
    const y = Math.floor(slot / LABEL.cols) * LABEL.h;
    c.fillStyle = "#e4e0d6";
    c.fillRect(x, y, LABEL.w, LABEL.h);
    c.fillStyle = "#16181c";
    c.textBaseline = "alphabetic";
    c.font = `700 40px ${MONO}`;
    c.fillText(`#${pr.n}`, x + 14, y + 46);
    if (pr.draft) {
      c.font = `600 17px ${MONO}`;
      c.fillStyle = "#a8611a";
      c.fillText("DRAFT", x + LABEL.w - 74, y + 40);
      c.fillStyle = "#16181c";
    }
    c.font = `550 17px ${SANS}`;
    wrap(pr.title, LABEL.w - 28, 3, (s) => c.measureText(s).width).forEach((line, i) => c.fillText(line, x + 14, y + 74 + i * 21));
    // 条码由编号决定
    for (let i = 0, bx = x + 14; bx < x + LABEL.w - 16; i++) {
      const w = 1 + Math.floor(hash(pr.n, i) * 4);
      if (i % 2 === 0) c.fillRect(bx, y + LABEL.h - 24, w, 14);
      bx += w + 1;
    }
    texture.needsUpdate = true;
  }

  anchor(n: number, out: Vector3): boolean {
    const box = this.items.get(n);
    if (!box) return false;
    out.copy(box.home).add(at.set(0, box.scale * 0.2 + box.lift, box.scale * 0.24 + box.lift * 2));
    return true;
  }

  update(dt: number, hovered: number | null, still: boolean): void {
    const ease = still ? 1 : 1 - Math.exp(-dt * 8);
    for (const box of this.items.values()) {
      box.shown += ((box.gone ? 0 : 1) - box.shown) * ease;
      box.lift += ((box.pr.n === hovered ? 0.045 : 0) - box.lift) * ease;
      if (box.gone && box.shown < 0.02) {
        this.release(box);
        continue;
      }
      const { n } = box.pr;
      turn.setFromAxisAngle(UP, (hash(n, 1) - 0.5) * 0.24 * (1 - box.lift * 12));
      const scale = box.scale * (0.6 + 0.4 * box.shown);
      // 被指到的箱子从架子上抽出来一点
      at.copy(box.home).add(size.set(0, box.lift * 0.15 + (1 - box.shown) * 0.2, box.lift * 3));
      matrix.compose(at, turn, size.setScalar(box.shown < 0.02 ? 0 : scale));
      this.body.setMatrixAt(box.slot, matrix);
      at.add(size.set(0, 0.125, 0.296).applyQuaternion(turn).multiplyScalar(scale));
      matrix.compose(at, turn, size.setScalar(box.shown < 0.02 ? 0 : scale));
      this.label.setMatrixAt(box.slot, matrix);
    }
    this.body.instanceMatrix.needsUpdate = this.label.instanceMatrix.needsUpdate = true;
  }

  dispose(): void {
    this.art.texture.dispose();
    disposeGroup(this.group);
  }
}

/** 杯子落点与把手朝向:[x, z, 朝向] */
const CUPS: readonly (readonly [number, number, number])[] = [
  [-0.36, -1.62, 0.6],
  [0.1, -1.56, 2.2],
  [0.13, -1.88, 1.2],
  [-1.2, -1.6, 3.6],
  [-1.52, -1.86, 4.4],
  [0.02, -2.1, 0.2],
];

const STEAM = /* glsl */ `
  varying vec2 vUv; uniform float uTime, uHeat;
  float n(vec2 p) { vec2 i = floor(p), f = fract(p); f = f * f * (3.0 - 2.0 * f);
    #define R(o) fract(sin(dot(i + o, vec2(127.1, 311.7))) * 43758.5)
    return mix(mix(R(vec2(0.0)), R(vec2(1.0, 0.0)), f.x), mix(R(vec2(0.0, 1.0)), R(vec2(1.0)), f.x), f.y); }
  void main() {
    vec2 p = vUv;
    p.x += (n(vec2(p.y * 3.0 - uTime * 0.5, 1.7)) - 0.5) * 0.5 * p.y;
    float wisp = n(vec2(p.x * 7.0, p.y * 4.0 - uTime * 0.7)) * n(vec2(p.x * 13.0 + 4.0, p.y * 6.0 - uTime));
    float a = smoothstep(0.12, 0.5, wisp) * (1.0 - smoothstep(0.1, 0.5, abs(p.x - 0.5))) * smoothstep(0.0, 0.12, p.y) * pow(clamp(1.0 - p.y, 0.0, 1.0), 1.6);
    gl_FragColor = vec4(vec3(0.62, 0.66, 0.74) * a * 0.12 * uHeat, 1.0);
  }`;

/** 照片、海报、杯子、挂钟、机箱、纸篓与发光件。 */
export class Props {
  readonly group = new Group();
  private readonly cups: InstancedMesh;
  private readonly coffee: InstancedMesh;
  private readonly steam: Mesh;
  private readonly steamMaterial: ShaderMaterial;
  private cupCount = 0;
  /** 刚被点到的杯子蹦一下,热气跟着旺一阵 */
  private served = 0;
  private readonly hop = new Swing(17, 5);
  private surge = 0;
  private readonly photoArt = sheet(PHOTOS.cols * PHOTOS.cell, PHOTOS.rows * PHOTOS.cell * 1.25);
  private readonly photos: InstancedMesh;
  private photoCount = 0;
  private readonly photoSway = Array.from({ length: PHOTOS.cols * PHOTOS.rows }, () => new Swing(8, 1.6));
  private readonly poster = sheet(512, 720);
  private posterTag: string | null = null;
  private readonly hands: Record<"h" | "m" | "s", Mesh>;
  private readonly fans: ShaderMaterial;
  private readonly spin = new Float32Array(FANS);
  private readonly speed = new Float32Array(FANS);
  private readonly balls: InstancedMesh;
  private readonly stripMaterial = new MeshBasicMaterial({ color: 0 });
  private readonly beamMaterial: ShaderMaterial;
  readonly laser: Mesh;
  /** 拍环境探针时不入镜的小件 */
  readonly hiddenFromProbe: Mesh[];

  constructor(private readonly shared: Shared) {
    const profile = [[0, 0], [0.034, 0], [0.038, 0.004], [0.041, 0.05], [0.041, 0.092], [0.0385, 0.092], [0.0375, 0.05], [0.033, 0.008], [0, 0.007]].map(([x, y]) => new Vector2(x, y));
    const cup = new LatheGeometry(profile, 32);
    const handle = new TorusGeometry(0.025, 0.0055, 8, 20, Math.PI).rotateZ(-Math.PI / 2).translate(0.038, 0.047, 0);
    const merged = mergeGeometries([cup, handle]);
    if (!merged) throw new Error("cup geometry mismatch");
    cup.dispose();
    handle.dispose();
    this.cups = new InstancedMesh(merged, lit(new MeshStandardMaterial({ color: 0x23262d, roughness: 0.32 }), shared, { key: "mug" }), CUPS.length);
    this.coffee = new InstancedMesh(new CircleGeometry(0.0375, 24).rotateX(-Math.PI / 2), lit(new MeshStandardMaterial({ color: 0x140803, roughness: 0.08 }), shared, { key: "coffee" }), CUPS.length);
    this.cups.castShadow = this.cups.receiveShadow = true;
    this.cups.count = this.coffee.count = 0;
    CUPS.forEach((_, i) => this.placeCup(i, 0));
    this.steamMaterial = new ShaderMaterial({ uniforms: { uTime: shared.uTime, uHeat: { value: 1 } }, vertexShader: "varying vec2 vUv; void main() { vUv = uv; vec4 p = viewMatrix * modelMatrix * vec4(0.0, position.y, 0.0, 1.0); p.x += position.x; gl_Position = projectionMatrix * p; }", fragmentShader: STEAM, transparent: true, depthWrite: false, blending: AdditiveBlending });
    this.steam = new Mesh(new PlaneGeometry(0.1, 0.24).translate(0, 0.12, 0), this.steamMaterial);
    this.steam.position.set(CUPS[0][0], DESK.y + 0.09, CUPS[0][1]);
    this.steam.visible = false;

    const photo = plate(0.094, 0.1175);
    const cells = PHOTOS.cols * PHOTOS.rows;
    photo.setAttribute("aCell", new InstancedBufferAttribute(Float32Array.from({ length: cells }, (_, i) => i), 1));
    this.photos = new InstancedMesh(photo, atlasMaterial(shared, this.photoArt.texture, PHOTOS.cols, PHOTOS.rows, "photo"), cells);
    this.photos.count = 0;
    this.photos.frustumCulled = false;
    this.photos.castShadow = true;

    const print = new Mesh(plate(0.45, 0.633), lit(new MeshStandardMaterial({ map: this.poster.texture, roughness: 0.55 }), shared, { key: "print" }));
    print.position.set(0.35, 1.58, 2.281);
    print.rotation.y = Math.PI;

    const hand = (length: number, width: number, color: number, z: number) => {
      const mesh = new Mesh(new BoxGeometry(width, length, 0.0015).translate(0, length * 0.42, 0), lit(new MeshStandardMaterial({ color, roughness: 0.5 }), shared, { key: "hand" }));
      mesh.position.set(CLOCK.x, CLOCK.y, CLOCK.z + z);
      return mesh;
    };
    this.hands = { h: hand(0.075, 0.0075, 0x0b0c0e, 0), m: hand(0.11, 0.0055, 0x0b0c0e, 0.003), s: hand(0.12, 0.0018, 0xb3261e, 0.006) };

    this.fans = new ShaderMaterial({
      uniforms: { uSpin: { value: this.spin }, uGlow: { value: new Float32Array(FANS) }, uStrip: shared.uStrip },
      vertexShader: "varying vec2 vUv; void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }",
      fragmentShader: /* glsl */ `
        varying vec2 vUv; uniform float uSpin[${FANS}], uGlow[${FANS}]; uniform vec3 uStrip;
        void main() {
          float slot = vUv.y * ${FANS}.0;
          int i = int(clamp(slot, 0.0, ${FANS - 1}.0));
          float glow = uGlow[i];
          float angle = uSpin[i];
          vec2 p = vec2((vUv.x - 0.5) * ${((PC.w / PC.h) * FANS).toFixed(4)}, fract(slot) - 0.5) * 2.0;
          float r = length(p);
          float a = atan(p.y, p.x) + angle + r * 1.1;
          float blade = smoothstep(0.25, 0.45, abs(sin(a * 3.5)));
          float off = (r - 0.86) * 22.0;
          float ring = exp(-off * off);
          vec3 idle = uStrip * 0.12;
          vec3 light = mix(idle, vec3(1.0, 0.45, 0.08) * 1.4, glow);
          vec3 c = light * (ring * 2.2 + blade * (1.0 - smoothstep(0.4, 0.84, r)) * smoothstep(0.14, 0.2, r) * 0.22);
          gl_FragColor = vec4(c + 0.002, 1.0);
        }`,
    });
    const panel = new Mesh(new PlaneGeometry(PC.w, PC.h), this.fans);
    panel.position.set(PC.x, PC.y, PC.z);

    this.balls = new InstancedMesh(crumpled(), lit(new MeshStandardMaterial({ color: 0xcfcabd, roughness: 0.95, flatShading: true }), shared, { key: "ball", shade: [0.66, 0.7, 1], rim: 0 }), BALLS);
    this.balls.count = 0;
    this.balls.receiveShadow = true;
    for (let i = 0; i < BALLS; i++) {
      const layer = Math.floor(i / 9);
      const u = ((i % 3) - 1) * 0.12 + (hash(i, 1) - 0.5) * 0.04;
      const v = (Math.floor((i % 9) / 3) - 1) * 0.095 + (hash(i, 2) - 0.5) * 0.03;
      const cos = Math.cos(BASKET.turn);
      const sin = Math.sin(BASKET.turn);
      matrix.compose(at.set(BASKET.x + u * cos + v * sin, 0.05 + layer * 0.052, BASKET.z - u * sin + v * cos), turn.setFromAxisAngle(size.set(hash(i, 3), hash(i, 4), 0.3).normalize(), i * 2.1), size.setScalar(0.9 + hash(i, 5) * 0.3));
      this.balls.setMatrixAt(i, matrix);
    }

    this.beamMaterial = new ShaderMaterial({
      uniforms: { uLamp: shared.uLamp },
      vertexShader: "varying float vAlong, vFacing; void main() { vAlong = uv.y; vec4 mv = modelViewMatrix * vec4(position, 1.0); vFacing = abs(dot(normalize(normalMatrix * normal), normalize(-mv.xyz))); gl_Position = projectionMatrix * mv; }",
      fragmentShader: "varying float vAlong, vFacing; uniform vec3 uLamp; void main() { gl_FragColor = vec4(uLamp * 0.13 * pow(clamp(vAlong, 0.0, 1.0), 1.6) * smoothstep(0.0, 0.75, vFacing), 1.0); }",
      blending: AdditiveBlending,
      transparent: true,
      depthWrite: false,
      side: DoubleSide,
    });
    const strip = new Mesh(new BoxGeometry(STRIP.w, 0.01, 0.008), this.stripMaterial);
    strip.position.set(STRIP.x, STRIP.y, STRIP.z);
    // 灯罩口洒出来的一束光:锥面,越靠边越淡
    const mouth = 0.085;
    const drop = LAMP_POOL.distanceTo(LAMP_HEAD) - mouth;
    const beam = new Mesh(new CylinderGeometry(0.085, 0.3, drop, 40, 1, true).translate(0, -mouth - drop / 2, 0), this.beamMaterial);
    beam.position.copy(LAMP_HEAD);
    beam.quaternion.setFromUnitVectors(new Vector3(0, -1, 0), at.subVectors(LAMP_POOL, LAMP_HEAD).normalize());

    this.laser = new Mesh(new CircleGeometry(0.022, 20).rotateX(-Math.PI / 2), new MeshBasicMaterial({ color: new Color(9, 0.25, 0.2), side: DoubleSide }));
    this.laser.visible = false;

    this.hiddenFromProbe = [this.steam, this.laser, beam];
    this.group.add(this.cups, this.coffee, this.steam, this.photos, print, ...Object.values(this.hands), panel, this.balls, strip, beam, this.laser);
  }

  apply(payload: RoomPayload, frame: RoomFrame): void {
    this.cupCount = coffeeCups(frame.commitsToday);
    this.cups.count = this.coffee.count = this.cupCount;
    this.steam.visible = this.cupCount > 0;
    this.balls.count = Math.min(BALLS, Math.ceil(frame.closed / 3));
    for (let i = 0; i < FANS; i++) {
      // 一个运行中的工作流点亮一把风扇
      this.speed[i] = i < frame.runs.length ? 22 : 2.4;
      this.fans.uniforms.uGlow.value[FANS - 1 - i] = i < frame.runs.length ? 1 : 0;
    }
    if (this.photoCount !== Math.min(payload.contributors.length, PHOTOS.cols * PHOTOS.rows)) this.hangPhotos(payload);
    this.drawPoster(payload);
  }

  /** `hop`:蹦起来的幅度,0 是稳稳放着。 */
  private placeCup(i: number, hop: number): void {
    const [x, z, angle] = CUPS[i];
    const y = DESK.y + Math.abs(hop) * 0.022;
    turn.setFromAxisAngle(UP, angle + hop * 0.22);
    this.cups.setMatrixAt(i, matrix.compose(at.set(x, y, z), turn, size.setScalar(1)));
    // 越早的杯子剩得越少
    at.y += i === 0 ? 0.078 : 0.02 + hash(i, 3) * 0.02;
    this.coffee.setMatrixAt(i, matrix.compose(at, turn, size.setScalar(i === 0 ? 1 : 0.93)));
  }

  /** 第 i 只杯子的中心。 */
  cupAt(i: number, out: Vector3): Vector3 {
    return out.set(CUPS[i][0], DESK.y + 0.05, CUPS[i][1]);
  }

  /** 点了第 i 只杯子。 */
  serve(i: number): void {
    this.placeCup(this.served, 0);
    this.served = i;
    this.hop.nudge();
    this.surge = 1;
  }

  get cupTotal(): number {
    return this.cupCount;
  }

  photoAt(index: number, out: Vector3): Vector3 {
    const col = index % PHOTOS.cols;
    const row = Math.floor(index / PHOTOS.cols);
    return out.set(PHOTOS.x + (col - (PHOTOS.cols - 1) / 2) * PHOTOS.dx, PHOTOS.y - (row - (PHOTOS.rows - 1) / 2) * PHOTOS.dy, -2.292);
  }

  get people(): number {
    return this.photoCount;
  }

  nudgePhoto(index: number): void {
    this.photoSway[index].nudge();
  }

  private hangPhotos({ contributors }: RoomPayload): void {
    const { context: c, texture } = this.photoArt;
    const w = PHOTOS.cell;
    const h = w * 1.25;
    this.photoCount = Math.min(contributors.length, PHOTOS.cols * PHOTOS.rows);
    this.photos.count = this.photoCount;
    contributors.slice(0, this.photoCount).forEach(({ login, avatarUrl }, i) => {
      const x = (i % PHOTOS.cols) * w;
      const y = Math.floor(i / PHOTOS.cols) * h;
      c.fillStyle = "#d9d5cb";
      c.fillRect(x, y, w, h);
      c.fillStyle = "#2a2d34";
      c.fillRect(x + 8, y + 8, w - 16, w - 16);
      c.font = `500 12px ${MONO}`;
      c.textAlign = "center";
      c.fillText(login.slice(0, 15), x + w / 2, y + h - 12);
      const image = new Image();
      image.crossOrigin = "anonymous";
      image.addEventListener("load", () => {
        c.save();
        // 旧照片:略褪色,和屋里的光融在一起
        c.filter = "saturate(0.72) contrast(0.95)";
        c.drawImage(image, x + 8, y + 8, w - 16, w - 16);
        c.restore();
        texture.needsUpdate = true;
      });
      image.src = `${avatarUrl}${avatarUrl.includes("?") ? "&" : "?"}s=128`;
    });
    c.textAlign = "left";
    texture.needsUpdate = true;
  }

  private drawPoster({ release, repo }: RoomPayload): void {
    const tag = release?.tag ?? "";
    if (tag === this.posterTag) return;
    this.posterTag = tag;
    const { context: c, texture } = this.poster;
    const { width: w, height: h } = c.canvas;
    c.fillStyle = "#101218";
    c.fillRect(0, 0, w, h);
    c.fillStyle = "#e6e2d8";
    c.textBaseline = "alphabetic";
    const [major, minor, patch] = (release?.tag ?? "v0.0.0").replace(/^v/, "").split(/[.-]/);
    c.font = `700 236px ${SANS}`;
    [major, minor, patch].forEach((part, i) => c.fillText(part ?? "0", 34, 222 + i * 200, w - 68));
    c.fillStyle = "#3b7bff";
    c.fillRect(w - 78, 46, 34, 34);
    c.fillStyle = "#8c8a84";
    c.font = `500 20px ${MONO}`;
    c.fillText(`${repo.name}  ${release?.tag ?? ""}`, 38, h - 34);
    texture.needsUpdate = true;
  }

  update(dt: number, time: number, frame: RoomFrame, shownHour: number, still: boolean): void {
    const second = frame.live ? (Date.now() / 1000) % 60 : 0;
    this.hands.h.rotation.z = -(shownHour / 12) * Math.PI * 2;
    this.hands.m.rotation.z = -(shownHour % 1) * Math.PI * 2;
    this.hands.s.rotation.z = -(Math.floor(second) / 60) * Math.PI * 2;
    if (!still) for (let i = 0; i < FANS; i++) this.spin[FANS - 1 - i] = (this.spin[FANS - 1 - i] + dt * this.speed[i]) % (Math.PI * 2);
    this.stripMaterial.color.copy(this.shared.uStrip.value).multiplyScalar(6);
    this.hop.update(dt, still);
    this.placeCup(this.served, this.hop.value);
    this.cups.instanceMatrix.needsUpdate = this.coffee.instanceMatrix.needsUpdate = true;
    this.surge = still ? 0 : this.surge * Math.exp(-dt * 0.9);
    this.steamMaterial.uniforms.uHeat.value = 1 + this.surge * 3;
    for (let i = 0; i < this.photoCount; i++) {
      this.photoSway[i].update(dt, still);
      const swing = (hash(i, 8) - 0.5) * 0.16 + this.photoSway[i].value * 0.2;
      this.photoAt(i, at);
      // 图钉在上沿:绕钉子摆
      at.x += Math.sin(swing) * 0.05;
      at.y += 0.05 - Math.cos(swing) * 0.05;
      matrix.compose(at, turn.setFromAxisAngle(size.set(0, 0, 1), swing), size.setScalar(1));
      this.photos.setMatrixAt(i, matrix);
    }
    this.photos.instanceMatrix.needsUpdate = true;
  }

  dispose(): void {
    for (const { texture } of [this.photoArt, this.poster]) texture.dispose();
    disposeGroup(this.group);
  }
}

/** 揉成团的废纸:细分二十面体按位置散列压出折痕。 */
function crumpled(): BufferGeometry {
  const geometry = new IcosahedronGeometry(0.045, 2);
  const position = geometry.getAttribute("position") as BufferAttribute;
  for (let i = 0; i < position.count; i++) {
    at.fromBufferAttribute(position, i);
    // 同一位置的重复顶点取同一个值,面才不会裂开
    const key = Math.round(at.x * 4000) * 73856093 + Math.round(at.y * 4000) * 19349663 + Math.round(at.z * 4000) * 83492791;
    at.multiplyScalar(0.78 + 0.34 * hash(key | 0));
    position.setXYZ(i, at.x, at.y, at.z);
  }
  geometry.computeVertexNormals();
  return geometry;
}

function disposeGroup(group: Group): void {
  group.traverse((object) => {
    if (!(object instanceof Mesh)) return;
    object.geometry.dispose();
    for (const material of [object.material].flat() as Material[]) material.dispose();
    if (object instanceof InstancedMesh) object.dispose();
  });
}
