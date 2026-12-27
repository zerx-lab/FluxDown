/** 他的装备:细框眼镜与头戴耳机。挂在头骨上,坐标以两眼中点的镜片平面为原点,z 朝脸前,单位米。 */
import {
  AdditiveBlending,
  BufferAttribute,
  BufferGeometry,
  CatmullRomCurve3,
  Color,
  CylinderGeometry,
  Group,
  MathUtils,
  Mesh,
  MeshBasicMaterial,
  MeshStandardMaterial,
  ShaderMaterial,
  TorusGeometry,
  TubeGeometry,
  Vector3,
  type IUniform,
} from "three";
import { mergeGeometries } from "three/examples/jsm/utils/BufferGeometryUtils.js";
import { lit, type Shared } from "./shading";

/** 镜片平面中点相对头骨的位置 */
export const LENS_AT = new Vector3(0, 0.058, 0.118);
/** 画出来的眼睛中心到中线的距离(眼骨比它更靠里) */
const EYE = 0.0425;
const LENS = { w: 0.0292, h: 0.0222 } as const;
/** 镜面沿脸的弧度:鼻梁处几乎贴着脸,越往外越往后 */
const wrap = (x: number) => -0.007 - x * x * 4.4;
/** 耳朵到中线的距离、耳朵在镜片平面后多远 */
const EAR = 0.112;
const BACK = -0.106;

type Point = readonly [number, number, number];

/** 圆角矩形镜框的轮廓 */
function outline(cx: number, count: number): Vector3[] {
  const squash = (v: number) => Math.sign(v) * Math.pow(Math.abs(v), 0.66);
  return Array.from({ length: count }, (_, i) => {
    const a = (i / count) * Math.PI * 2;
    const x = cx + squash(Math.cos(a)) * LENS.w;
    return new Vector3(x, squash(Math.sin(a)) * LENS.h - 0.002, wrap(x));
  });
}

const rim = (cx: number) => new TubeGeometry(new CatmullRomCurve3(outline(cx, 28), true), 56, 0.0014, 6, true);

const tube = (points: readonly Point[], radius: number, segments = 24) => new TubeGeometry(new CatmullRomCurve3(points.map(([x, y, z]) => new Vector3(x, y, z))), segments, radius, 8);

/** 镜片:轮廓的扇形面,uv 为镜片内坐标 */
function lens(cx: number): BufferGeometry {
  const edge = outline(cx, 40);
  const position: number[] = [];
  const uv: number[] = [];
  const push = (p: Vector3) => {
    position.push(p.x, p.y, p.z - 0.0004);
    uv.push((p.x - cx) / LENS.w, p.y / LENS.h);
  };
  const middle = new Vector3(cx, -0.002, wrap(cx));
  edge.forEach((point, i) => {
    push(middle);
    push(point);
    push(edge[(i + 1) % edge.length]);
  });
  const geometry = new BufferGeometry();
  geometry.setAttribute("position", new BufferAttribute(new Float32Array(position), 3));
  geometry.setAttribute("uv", new BufferAttribute(new Float32Array(uv), 2));
  return geometry;
}

/** 头梁:扁带子,顶上加厚的一段平滑过渡 */
function headband(points: readonly Point[]): BufferGeometry {
  const curve = new CatmullRomCurve3(points.map(([x, y, z]) => new Vector3(x, y, z)));
  const rings = 64;
  const sides = 14;
  const geometry = new TubeGeometry(curve, rings, 1, sides);
  const { position } = geometry.attributes;
  const vertex = new Vector3();
  for (let i = 0; i <= rings; i++) {
    const center = curve.getPointAt(i / rings);
    const padded = MathUtils.smoothstep(Math.sin((i / rings) * Math.PI), 0.62, 0.9);
    for (let j = 0; j <= sides; j++) {
      const at = i * (sides + 1) + j;
      vertex.fromBufferAttribute(position, at).sub(center);
      const thick = 0.0042 + 0.0032 * padded;
      vertex.set(vertex.x * thick, vertex.y * thick, vertex.z * (0.0095 + 0.0045 * padded)).add(center);
      position.setXYZ(at, vertex.x, vertex.y, vertex.z);
    }
  }
  geometry.computeVertexNormals();
  return geometry;
}

function merged(parts: BufferGeometry[]): BufferGeometry {
  const result = mergeGeometries(parts.map((part) => (part.index ? part.toNonIndexed() : part)));
  if (!result) throw new Error("gear geometry mismatch");
  for (const part of parts) part.dispose();
  return result;
}

/** 镜片反光:平时一层很淡的屏幕倒影;`uGlare` 升高时整片泛光,`uSweep` 从 0 到 1 扫过一道亮线。 */
const LENS_FRAGMENT = /* glsl */ `
  varying vec2 vUv;
  varying float vSquare;
  uniform vec3 uTint;
  uniform float uGlare, uSweep, uTime, uAlpha;
  void main() {
    float slope = vUv.x * 0.8 + vUv.y * 1.1;
    float sheen = smoothstep(0.05, 0.1, slope) * (1.0 - smoothstep(0.62, 0.67, slope)) * 0.05 + smoothstep(0.8, 0.85, slope) * 0.05;
    // 倒映的代码:几行长短不一、缓慢上移的亮条
    float row = floor(vUv.y * 5.0 - uTime * 0.6);
    float wide = fract(sin(row * 91.7) * 437.5);
    float text = step(fract(vUv.y * 5.0 - uTime * 0.6), 0.34) * step(-0.7, vUv.x) * step(vUv.x, wide * 1.3 - 0.6) * 0.07;
    float glare = uGlare * smoothstep(-0.9, 0.7, slope);
    float at = mix(-2.4, 2.4, uSweep);
    float sweep = (1.0 - smoothstep(0.16, 0.24, abs(slope - at))) * step(0.001, uSweep) * step(uSweep, 0.999);
    gl_FragColor = vec4((uTint * (sheen + text + glare) + vec3(1.6) * sweep) * uAlpha * smoothstep(0.35, 0.75, vSquare), 1.0);
  }
`;

export interface GearLight {
  uTint: IUniform<Color>;
  uGlare: IUniform<number>;
  uSweep: IUniform<number>;
  uTime: IUniform<number>;
  uAlpha: IUniform<number>;
}

export interface Gear {
  group: Group;
  meshes: Mesh[];
  lens: GearLight;
}

export function createGear(shared: Shared): Gear {
  const arm = (s: number) => tube([[s * 0.0712, 0.006, -0.0295], [s * 0.0835, 0.0062, -0.044], [s * 0.0893, 0.0052, -0.07], [s * 0.0945, 0.002, -0.108]], 0.0017);
  const frame = new Mesh(
    merged([rim(-EYE), rim(EYE), tube([[-0.0136, 0.003, -0.0078], [0, 0.0062, -0.0052], [0.0136, 0.003, -0.0078]], 0.0014, 8), arm(-1), arm(1)]),
    lit(new MeshStandardMaterial({ color: 0x0b0c14, roughness: 0.6 }), shared, { key: "glasses" }),
  );
  const uniforms: GearLight = { uTint: { value: new Color(0.45, 0.85, 1.2) }, uGlare: { value: 0 }, uSweep: { value: 0 }, uTime: { value: 0 }, uAlpha: { value: 1 } };
  const glass = new Mesh(
    merged([lens(-EYE), lens(EYE)]),
    new ShaderMaterial({
      uniforms: { ...uniforms },
      // 侧着看时反光淡出:远侧那片不会在头发上浮出倒影
      vertexShader: /* glsl */ `
        varying vec2 vUv;
        varying float vSquare;
        void main() {
          vUv = uv;
          vec4 at = modelViewMatrix * vec4(position, 1.0);
          vSquare = dot(normalize(normalMatrix * vec3(sign(position.x) * 0.35, 0.0, 0.94)), normalize(-at.xyz));
          gl_Position = projectionMatrix * at;
        }
      `,
      fragmentShader: LENS_FRAGMENT,
      blending: AdditiveBlending,
      transparent: true,
      depthWrite: false,
      side: 2,
    }),
  );

  const y = -0.014;
  const cup = (s: number) => new CylinderGeometry(0.036, 0.041, 0.03, 32).rotateZ((s * -Math.PI) / 2).translate(s * (EAR + 0.014), y, BACK);
  const pad = (s: number) => new TorusGeometry(0.033, 0.0115, 12, 32).rotateY(Math.PI / 2).translate(s * (EAR - 0.004), y, BACK);
  // 头梁压在头发外面
  const band = Array.from({ length: 17 }, (_, i): Point => {
    const a = (i / 16) * Math.PI;
    return [Math.cos(a) * (EAR + 0.02), y + 0.012 + Math.sin(a) * 0.202, BACK - Math.sin(a) * 0.012];
  });
  const phones = new Mesh(
    merged([cup(-1), cup(1), headband(band)]),
    lit(new MeshStandardMaterial({ color: 0xc9d2e6, roughness: 0.7 }), shared, { key: "phones", shade: [0.55, 0.6, 1], rim: 0.5 }),
  );
  const pads = new Mesh(
    merged([pad(-1), pad(1)]),
    lit(new MeshStandardMaterial({ color: 0x171a2b, roughness: 0.8 }), shared, { key: "pads" }),
  );
  const glow = new Mesh(
    merged([-1, 1].map((s) => new TorusGeometry(0.025, 0.0024, 8, 36).rotateY(Math.PI / 2).translate(s * (EAR + 0.0295), y, BACK))),
    new MeshBasicMaterial({ color: new Color(0.1, 2.6, 3.4) }),
  );
  const group = new Group();
  const meshes = [frame, phones, pads, glow, glass];
  for (const mesh of [frame, phones, pads]) mesh.castShadow = true;
  group.add(...meshes);
  return { group, meshes, lens: uniforms };
}
