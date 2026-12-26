/**
 * 猫的五官:眼睛、鼻子、嘴、胡须。坐标以头的中心为原点、z 朝脸前,尺寸与头部塑形时一致,整组再放大 `GROW` 倍。
 * 眼睛是贴在脸上的扁球:睁眼时自发光画出虹膜,合上后就是一片毛加一道弯线,睡着朝下弯、开心朝上弯。
 */
import { CatmullRomCurve3, Color, Group, Mesh, MeshStandardMaterial, SphereGeometry, TubeGeometry, Vector3, type BufferGeometry } from "three";
import { mergeGeometries } from "three/examples/jsm/utils/BufferGeometryUtils.js";
import { lit, type Shared } from "./shading";

/** 头中心在初始姿势里的位置(模型坐标)与放大倍数 */
export const HEAD_AT = new Vector3(0, 0.55, 0.425);
const GROW = 1.3;
export const FUR_BLACK = "vec3(0.022, 0.024, 0.05)";

const EYE = /* glsl */ `
  vec2 p = vAt.xy;
  float r = length(p);
  vec2 q = p - uLook;
  // 虹膜:上深下亮,外圈一道深边
  vec3 iris = mix(vec3(0.01, 0.3, 0.42), vec3(0.32, 1.25, 0.86), smoothstep(0.6, -0.75, p.y));
  iris *= 1.0 - 0.8 * smoothstep(0.74, 0.86, length(q));
  float pupil = length(vec2(q.x / uPupil, q.y / 0.7));
  vec3 eye = mix(vec3(0.004, 0.006, 0.02), iris, smoothstep(0.94, 1.06, pupil));
  eye = mix(eye, vec3(1.5), 1.0 - smoothstep(0.2, 0.25, length(p - vec2(0.27, 0.36))));
  eye = mix(eye, vec3(0.9), 1.0 - smoothstep(0.09, 0.13, length(p - vec2(-0.26, -0.36))));
  // 上眼线粗、下眼线细
  float lid = 0.78 - uLid * 1.73 - 0.26 * p.x * p.x;
  float open = (1.0 - smoothstep(lid - 0.03, lid + 0.03, p.y)) * (1.0 - smoothstep(0.86, 0.92, r)) * (1.0 - smoothstep(0.86, 0.97, uLid));
  float bend = mix(-0.3 + 0.62 * p.x * p.x, 0.22 - 0.85 * p.x * p.x, uHappy);
  float line = (1.0 - smoothstep(0.07, 0.12, abs(p.y - bend))) * (1.0 - smoothstep(0.7, 0.78, abs(p.x))) * smoothstep(0.86, 0.97, uLid);
  diffuseColor.rgb = mix(diffuseColor.rgb, vec3(0.55, 0.58, 0.8), line) * (1.0 - open);
  totalEmissiveRadiance += eye * open * 0.8 + line * vec3(0.1, 0.12, 0.2);
`;

/** 口鼻两团肉垫的外形,与塑形脚本一致:贴着表面画嘴 */
function muzzle(x: number, y: number): Vector3 {
  const side = Math.sign(x || 1) * 0.0155;
  const u = (x - side) / 0.0245;
  const v = (y + 0.03) / 0.0195;
  return new Vector3(x, y, 0.068 + 0.024 * Math.sqrt(Math.max(0, 1 - u * u - v * v)) + 0.0006);
}

function merged(parts: BufferGeometry[]): BufferGeometry {
  const result = mergeGeometries(parts);
  if (!result) throw new Error("cat face geometry mismatch");
  for (const part of parts) part.dispose();
  return result;
}

const thread = (points: Vector3[], radius: number) => new TubeGeometry(new CatmullRomCurve3(points), 14, radius, 5);

export class CatFace {
  readonly group = new Group();
  readonly uniforms = { uLid: { value: 0 }, uHappy: { value: 0 }, uPupil: { value: 0.4 }, uLook: { value: new Vector3() } };
  private readonly mouth: Mesh;

  constructor(shared: Shared) {
    const { group, uniforms } = this;
    group.position.copy(HEAD_AT);
    group.scale.setScalar(GROW);

    const eyeball = new SphereGeometry(1, 32, 20);
    const eyes = lit(new MeshStandardMaterial({ roughness: 1 }), shared, {
      key: "cat-eye",
      shade: [0.6, 0.62, 1],
      vertexPars: "varying vec3 vAt;",
      vertexBody: "vAt = position;",
      fragmentPars: "varying vec3 vAt; uniform float uLid, uHappy, uPupil; uniform vec3 uLookAt;\n#define uLook uLookAt.xy",
      color: `diffuseColor.rgb = ${FUR_BLACK};`,
      emissive: EYE,
      uniforms: { uLid: uniforms.uLid, uHappy: uniforms.uHappy, uPupil: uniforms.uPupil, uLookAt: uniforms.uLook },
    });
    for (const s of [-1, 1]) {
      const eye = new Mesh(eyeball, eyes);
      eye.position.set(s * 0.0428, 0.0055, 0.0715);
      eye.rotation.set(-0.06, s * 0.45, s * 0.07);
      eye.scale.set(0.0275, 0.03, 0.0105);
      group.add(eye);
    }

    const nose = new Mesh(new SphereGeometry(1, 20, 14), lit(new MeshStandardMaterial({ color: new Color(0.86, 0.3, 0.36), roughness: 1 }), shared, { key: "cat-nose", shade: [0.75, 0.6, 0.9] }));
    const tip = nose.geometry.attributes.position;
    // 上宽下窄的圆三角
    for (let i = 0; i < tip.count; i++) tip.setX(i, tip.getX(i) * (0.72 + 0.4 * tip.getY(i)));
    nose.position.set(0, -0.0165, 0.087);
    nose.scale.set(0.0078, 0.0052, 0.005);
    group.add(nose);

    const curve = (s: number) => thread([muzzle(s * 0.0005, -0.024), muzzle(s * 0.0018, -0.0325), muzzle(s * 0.008, -0.0375), muzzle(s * 0.0145, -0.0345)], 0.0008);
    const whisker = (s: number, y: number, up: number) => thread([new Vector3(s * 0.03, -0.029 + y, 0.08), new Vector3(s * 0.068, -0.027 + y + up * 0.5, 0.077), new Vector3(s * 0.112, -0.03 + y + up, 0.062)], 0.00055);
    const ink = lit(new MeshStandardMaterial({ color: new Color(0.1, 0.06, 0.12), roughness: 1 }), shared, { key: "cat-ink" });
    const pale = lit(new MeshStandardMaterial({ color: new Color(0.8, 0.82, 0.95), roughness: 1 }), shared, { key: "cat-whisker" });
    group.add(new Mesh(merged([curve(-1), curve(1)]), ink));
    group.add(new Mesh(merged([-1, 1].flatMap((s) => [whisker(s, 0.006, 0.014), whisker(s, 0, 0), whisker(s, -0.006, -0.013)])), pale));

    this.mouth = new Mesh(new SphereGeometry(1, 20, 14), lit(new MeshStandardMaterial({ color: new Color(0.5, 0.08, 0.14), roughness: 1 }), shared, { key: "cat-mouth", shade: [0.7, 0.5, 0.7] }));
    this.mouth.position.set(0, -0.043, 0.074);
    group.add(this.mouth);
    this.open(0);
  }

  /** 张嘴:0..1 */
  open(amount: number): void {
    this.mouth.visible = amount > 0.03;
    this.mouth.scale.set(0.0085 + 0.004 * amount, 0.001 + 0.014 * amount, 0.012);
    this.mouth.position.y = -0.04 - 0.008 * amount;
  }
}
