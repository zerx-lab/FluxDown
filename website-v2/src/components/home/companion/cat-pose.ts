/**
 * 粒子猫的数据与姿势混合:读取 `cat.bin`,把「各动作的权重 + 步态相位」变成一组骨骼矩阵。
 * 权重变化很快且粒子本就松散,矩阵直接线性混合即可,不需要四元数插值。
 */
import { CLIPS, FIXED, FRAMES, HEADER, STRIDE, type ClipName } from "./cat-format";

export interface CatData {
  /** 身体粒子数;取任意前缀都均匀,低配设备只画一部分 */
  body: number;
  /** 五官粒子数,接在身体之后 */
  face: number;
  joints: number;
  head: number;
  /** 头的转动支点(绑定姿势) */
  pivot: readonly [number, number, number];
  /** 顶点缓冲内容,布局见 `cat-format.ts` */
  vertices: Uint8Array<ArrayBuffer>;
  frames: Int16Array<ArrayBuffer>;
}

export function parseCat(file: ArrayBuffer): CatData {
  const [body, face, joints, frames, head] = new Uint16Array(file, 0, HEADER);
  const [x, y, z] = new Int16Array(file, 10, 3);
  const start = HEADER * 2;
  const split = start + (body + face) * STRIDE;
  if (frames !== FRAMES || file.byteLength !== split + frames * joints * 24) throw new Error("cat.bin does not match cat-format.ts");
  return {
    body,
    face,
    joints,
    head,
    pivot: [x / FIXED, y / FIXED, z / FIXED],
    vertices: new Uint8Array(file, start, (body + face) * STRIDE),
    frames: new Int16Array(file, split),
  };
}

export type Weights = Record<ClipName, number>;
const NAMES = Object.keys(CLIPS) as ClipName[];

export class CatPose {
  /** 每根骨三个 vec4(3×4 行主序),直接作为 uniform 上传 */
  readonly bones: Float32Array<ArrayBuffer>;
  /** 当前姿势里头的转动支点(模型坐标) */
  readonly pivot = new Float32Array(3);

  constructor(private readonly data: CatData) {
    this.bones = new Float32Array(data.joints * 12);
  }

  /** `phase`:各循环动作的相位(圈数,取小数部分);权重不必归一。 */
  blend(weights: Weights, phase: Record<ClipName, number>): void {
    const { bones } = this;
    bones.fill(0);
    let total = 0;
    for (const name of NAMES) total += weights[name];
    for (const name of NAMES) {
      const share = weights[name] / total;
      if (share < 0.004) continue;
      const [start, count] = CLIPS[name];
      const at = (phase[name] - Math.floor(phase[name])) * count;
      const whole = Math.floor(at) % count;
      this.add(start + whole, share * (1 - (at - Math.floor(at))));
      if (count > 1) this.add(start + ((whole + 1) % count), share * (at - Math.floor(at)));
    }
    const [x, y, z] = this.data.pivot;
    for (let row = 0; row < 3; row++) {
      const at = this.data.head * 12 + row * 4;
      this.pivot[row] = bones[at] * x + bones[at + 1] * y + bones[at + 2] * z + bones[at + 3];
    }
  }

  private add(frame: number, weight: number): void {
    const { bones } = this;
    const { frames } = this.data;
    const base = frame * bones.length;
    const scale = weight / FIXED;
    for (let i = 0; i < bones.length; i++) bones[i] += frames[base + i] * scale;
  }
}
