/**
 * 矮柜上那台双卡座音响在放歌时的样子:喇叭边缘随低音发亮、调谐窗里跳频谱、卡带转动,音符从顶上飘出来。
 * 机身是烘焙好的家具,这里只在它的前脸上叠一层光。
 */
import { AdditiveBlending, Color, Group, InstancedBufferAttribute, InstancedMesh, Matrix4, Mesh, PlaneGeometry, Quaternion, SRGBColorSpace, ShaderMaterial, Vector3, type Camera } from "three";
import type { Music } from "./music";
import { BANDS } from "./spectrum";

/** 前脸中心与朝向:机身略微斜着放 */
const FACE = { x: 1.18, y: 0.63, z: -1.884, turn: 0.112 } as const;
const GLOW = { w: 0.62, h: 0.26 } as const;
const NOTES = 14;
const LIFE = 3.4;
/** 没有明显鼓点时也隔这么久飘出一个(秒) */
const DRIFT = 1.1;

/** 坐标单位是米,原点在前脸中心;各部件的位置量自模型 */
const GLOW_FRAGMENT = /* glsl */ `
  varying vec2 vAt;
  uniform vec3 uTone;
  uniform float uLevels[${BANDS}];
  uniform float uPower, uBass, uBeat, uSpin;
  float bell(float x) { return exp(-x * x); }
  float speaker(vec2 centre) {
    float r = length(vAt - centre) / 0.0585;
    float rim = bell((r - 1.0) * 15.0) * (0.16 + uBass * 1.0);
    // 鼓点从纸盆中间推出来一圈
    float wave = bell((r - mix(0.95, 0.25, uBeat)) * 8.0) * uBeat * 0.7 * step(r, 1.05);
    float cone = smoothstep(1.0, 0.0, r) * uBass * 0.25;
    return rim + wave + cone;
  }
  float reel(vec2 centre) {
    vec2 p = vAt - centre;
    float r = length(p) / 0.0135;
    float spokes = smoothstep(0.35, 0.8, cos(atan(p.y, p.x) * 3.0 + uSpin));
    return smoothstep(1.0, 0.85, r) * (0.25 + spokes * smoothstep(0.2, 0.35, r));
  }
  void main() {
    float light = speaker(vec2(-0.232, -0.031)) + speaker(vec2(0.186, -0.039));
    vec2 dial = (vAt - vec2(-0.144, 0.0585)) / vec2(0.238, 0.0215);
    if (all(greaterThan(dial, vec2(0.0))) && all(lessThan(dial, vec2(1.0)))) {
      vec2 grid = dial * vec2(${BANDS}.0, 5.0);
      vec2 cell = abs(fract(grid) - 0.5);
      float lit = step(floor(grid.y) + 0.5, uLevels[int(grid.x)] * 5.0);
      light += smoothstep(0.42, 0.32, max(cell.x, cell.y)) * mix(0.06, 1.5, lit);
    }
    light += (reel(vec2(0.0254, -0.0206)) + reel(vec2(0.0641, -0.0198))) * 0.9;
    gl_FragColor = vec4(uTone * light * uPower * 1.5, 1.0);
  }`;

const NOTE_FRAGMENT = /* glsl */ `
  varying vec2 vAt; varying vec2 vLook;
  uniform vec3 uTone;
  float head(vec2 c) { vec2 p = mat2(0.92, -0.39, 0.39, 0.92) * (vAt - c); return length(p / vec2(0.15, 0.105)) - 1.0; }
  float bar(vec2 lo, vec2 hi) { vec2 d = max(lo - vAt, vAt - hi); return max(d.x, d.y) * 8.0; }
  void main() {
    float d;
    if (vLook.y < 0.5) {
      d = min(head(vec2(-0.1, -0.28)), bar(vec2(0.0, -0.27), vec2(0.045, 0.38)));
      float along = clamp((0.38 - vAt.y) / 0.34, 0.0, 1.0);
      vec2 flag = vec2(0.045 + 0.24 * sqrt(along) - 0.06 * along * along, vAt.y);
      if (vAt.y < 0.38 && vAt.y > 0.04) d = min(d, (abs(vAt.x - flag.x) - 0.05 * (1.0 - along * 0.7)) * 8.0);
    } else {
      float slope = 0.12 * (vAt.x + 0.17);
      d = min(head(vec2(-0.27, -0.3)), head(vec2(0.2, -0.24)));
      d = min(d, min(bar(vec2(-0.17, -0.29), vec2(-0.125, 0.3)), bar(vec2(0.3, -0.23), vec2(0.345, 0.34))));
      if (vAt.x > -0.17 && vAt.x < 0.345) d = min(d, (abs(vAt.y - 0.26 - slope) - 0.055) * 8.0);
    }
    float a = smoothstep(0.12, -0.12, d);
    gl_FragColor = vec4(uTone * a * vLook.x * 1.6, 1.0);
  }`;

interface Note {
  age: number;
  from: Vector3;
  /** 左右摆动的相位 */
  phase: number;
  size: number;
}

const matrix = new Matrix4();
const at = new Vector3();
const size = new Vector3();
const roll = new Quaternion();
const FORWARD = new Vector3(0, 0, 1);

export class Boombox {
  readonly group = new Group();
  private readonly glow: ShaderMaterial;
  private readonly face: Mesh;
  private readonly notes: InstancedMesh;
  private readonly look: InstancedBufferAttribute;
  private flying: Note[] = [];
  private readonly tone = new Color();
  private readonly target = new Color();
  private power = 0;
  private beats = 0;
  private since = 0;

  constructor() {
    const light = { blending: AdditiveBlending, transparent: true, depthWrite: false } as const;
    this.glow = new ShaderMaterial({
      ...light,
      uniforms: { uTone: { value: this.tone }, uLevels: { value: new Float32Array(BANDS) }, uPower: { value: 0 }, uBass: { value: 0 }, uBeat: { value: 0 }, uSpin: { value: 0 } },
      vertexShader: "varying vec2 vAt; void main() { vAt = position.xy; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }",
      fragmentShader: GLOW_FRAGMENT,
    });
    this.face = new Mesh(new PlaneGeometry(GLOW.w, GLOW.h), this.glow);
    this.face.position.set(FACE.x, FACE.y, FACE.z);
    this.face.rotation.y = FACE.turn;
    // 喇叭比面板凸出一厘米
    this.face.translateZ(0.013);

    const plane = new PlaneGeometry(1, 1);
    this.look = new InstancedBufferAttribute(new Float32Array(NOTES * 2), 2);
    plane.setAttribute("aLook", this.look);
    const material = new ShaderMaterial({
      ...light,
      uniforms: { uTone: { value: this.tone } },
      vertexShader: "attribute vec2 aLook; varying vec2 vAt, vLook; void main() { vAt = position.xy; vLook = aLook; gl_Position = projectionMatrix * modelViewMatrix * instanceMatrix * vec4(position, 1.0); }",
      fragmentShader: NOTE_FRAGMENT,
    });
    this.notes = new InstancedMesh(plane, material, NOTES);
    this.notes.frustumCulled = false;
    this.notes.count = 0;
    this.group.add(this.face, this.notes);
    this.group.visible = false;
  }

  /** `still`:动画停着,不亮灯也不飘音符。 */
  update(dt: number, still: boolean, music: Music, camera: Camera): void {
    const { playing, waiting, tone } = music.get();
    const { spectrum } = music;
    const on = playing && !waiting && !still;
    this.power += ((on ? 1 : 0) - this.power) * (still ? 1 : 1 - Math.exp(-dt * 4));
    if (still) this.flying = [];
    this.group.visible = this.power > 0.01 || this.flying.length > 0;
    if (!this.group.visible) return;

    this.tone.lerp(this.target.setRGB(tone[0], tone[1], tone[2], SRGBColorSpace), 1 - Math.exp(-dt * 3));
    const { uLevels, uPower, uBass, uBeat, uSpin } = this.glow.uniforms;
    (uLevels.value as Float32Array).set(spectrum.levels);
    uPower.value = this.power;
    uBass.value = spectrum.bass;
    uBeat.value = spectrum.beat;
    uSpin.value = (uSpin.value + dt * 3.2 * this.power) % (Math.PI * 2);

    this.since += dt;
    if (on && (spectrum.beats !== this.beats || this.since > DRIFT)) this.emit();
    this.beats = spectrum.beats;
    this.fly(dt, camera);
  }

  private emit(): void {
    this.since = 0;
    if (this.flying.length >= NOTES) return;
    this.flying.push({
      age: 0,
      from: new Vector3(FACE.x + (Math.random() - 0.5) * 0.44, 0.76, FACE.z + 0.02),
      phase: Math.random() * Math.PI * 2,
      size: 0.05 + Math.random() * 0.03,
    });
  }

  private fly(dt: number, camera: Camera): void {
    this.flying = this.flying.filter((note) => (note.age += dt) < LIFE);
    this.notes.count = this.flying.length;
    this.flying.forEach((note, i) => {
      const { age, from, phase } = note;
      const t = age / LIFE;
      // 往屋里飘着升起:头顶就是搁板,直着上去会穿过它
      at.set(from.x + Math.sin(phase + age * 1.9) * 0.05, from.y + age * 0.17, from.z + 0.06 + age * 0.17);
      roll.setFromAxisAngle(FORWARD, Math.sin(phase + age * 2.3) * 0.28).premultiply(camera.quaternion);
      matrix.compose(at, roll, size.setScalar(note.size * Math.min(1, age * 5)));
      this.notes.setMatrixAt(i, matrix);
      this.look.setXY(i, Math.min(1, age * 4) * (1 - t) ** 0.8, phase > Math.PI ? 1 : 0);
    });
    this.notes.instanceMatrix.needsUpdate = this.look.needsUpdate = true;
  }

  dispose(): void {
    this.face.geometry.dispose();
    this.glow.dispose();
    this.notes.geometry.dispose();
    (this.notes.material as ShaderMaterial).dispose();
    this.notes.dispose();
  }
}
