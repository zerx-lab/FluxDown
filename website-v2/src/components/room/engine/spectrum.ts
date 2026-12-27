/** 正在放的歌的频谱与鼓点。选歌面板与屋里的音响都读它;每帧更新一次。 */
import { MathUtils } from "three";

export const BANDS = 24;
const LOWEST = 45;
const HIGHEST = 12_000;
/** 前几段算低音 */
const BASS = 4;
/** 两次鼓点至少隔这么久(秒):跟着它闪的灯每秒不超过三下 */
const GAP = 0.36;

export class Spectrum {
  /** 各频段的响度 0..1,由低到高 */
  readonly levels = new Float32Array(BANDS);
  /** 低音的响度 0..1 */
  bass = 0;
  /** 鼓点刚落下时为 1,随后衰减 */
  beat = 0;
  /** 已经落下多少次鼓点 */
  beats = 0;
  private node: AnalyserNode | null = null;
  private bins = new Uint8Array(0);
  /** 各频段的起止频点,共 `BANDS + 1` 个 */
  private edges: number[] = [];
  private average = 0;
  private since = 0;

  /** 返回接在声源后面的分析节点。 */
  open(context: AudioContext): AnalyserNode {
    const node = new AnalyserNode(context, { fftSize: 4096, smoothingTimeConstant: 0.55 });
    this.bins = new Uint8Array(node.frequencyBinCount);
    const width = context.sampleRate / node.fftSize;
    this.edges = [];
    for (let i = 0; i <= BANDS; i++) {
      const at = Math.round((LOWEST * (HIGHEST / LOWEST) ** (i / BANDS)) / width);
      // 低频处频点太稀,每段至少占一个
      this.edges.push(i === 0 ? at : Math.max(at, this.edges[i - 1] + 1));
    }
    this.node = node;
    return node;
  }

  /** `still`:动画停着,一律当作没有声音。 */
  update(dt: number, still: boolean): void {
    const { node, bins, edges, levels } = this;
    if (!node || still) {
      levels.fill(0);
      this.bass = this.beat = 0;
      return;
    }
    node.getByteFrequencyData(bins);
    let low = 0;
    for (let i = 0; i < BANDS; i++) {
      let peak = 0;
      for (let bin = edges[i]; bin < edges[i + 1]; bin++) peak = Math.max(peak, bins[bin]);
      // 高频天生弱一些,抬一点才看得见
      const level = MathUtils.clamp(((peak / 255) * (0.86 + (0.3 * i) / BANDS) - 0.25) / 0.7, 0, 1) ** 1.5;
      levels[i] = Math.max(level, levels[i] - dt * 1.7);
      if (i < BASS) low += level / BASS;
    }
    this.since += dt;
    this.beat *= Math.exp(-dt * 4.5);
    if (low > 0.2 && low > this.average * 1.12 && this.since > GAP) {
      this.beat = 1;
      this.beats += 1;
      this.since = 0;
    }
    this.average += (low - this.average) * (1 - Math.exp(-dt * 2));
    this.bass += (low - this.bass) * (1 - Math.exp(-dt * 14));
  }
}
