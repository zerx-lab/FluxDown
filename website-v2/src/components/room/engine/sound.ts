import { Music } from "./music";

/** 屋里的声响现场合成,没有音频文件;歌由 `Music` 播放。默认静音,只在用户打开后才创建音频上下文。 */
export class Sound {
  readonly music = new Music();
  private context: AudioContext | null = null;
  private master: GainNode | null = null;
  private noise: AudioBuffer | null = null;
  private rain: GainNode | null = null;
  private purr: GainNode | null = null;
  /** 呼噜的颤动幅度,叠加在 `purr` 的增益上 */
  private depth: GainNode | null = null;
  private purrs = false;
  private level = 0;
  on = false;

  /** 须在用户手势里调用。 */
  toggle(on: boolean): void {
    this.on = on;
    if (on && !this.context) this.open();
    if (on) this.music.play();
    else this.music.pause();
    if (!this.context || !this.master) return;
    if (on) void this.context.resume();
    this.master.gain.setTargetAtTime(on ? 0.5 : 0, this.context.currentTime, 0.15);
  }

  private open(): void {
    const context = new AudioContext();
    const master = context.createGain();
    master.gain.value = 0;
    master.connect(context.destination);
    const noise = context.createBuffer(1, context.sampleRate * 4, context.sampleRate);
    const samples = noise.getChannelData(0);
    for (let i = 0; i < samples.length; i++) samples[i] = Math.random() * 2 - 1;

    const loop = (type: BiquadFilterType, frequency: number, q: number): GainNode => {
      const source = new AudioBufferSourceNode(context, { buffer: noise, loop: true });
      const filter = new BiquadFilterNode(context, { type, frequency, Q: q });
      const gain = new GainNode(context, { gain: 0 });
      source.connect(filter).connect(gain).connect(master);
      source.start();
      return gain;
    };
    // 屋里的底噪:机箱风声
    loop("lowpass", 220, 0.4).gain.value = 0.05;
    this.rain = loop("bandpass", 1500, 0.35);
    this.purr = loop("lowpass", 95, 3);
    const beat = new OscillatorNode(context, { frequency: 24 });
    this.depth = new GainNode(context, { gain: 0 });
    beat.connect(this.depth).connect(this.purr.gain);
    beat.start();
    this.music.open(context);
    this.context = context;
    this.master = master;
    this.noise = noise;
    this.setRain(this.level);
  }

  setRain(level: number): void {
    this.level = level;
    if (this.context && this.rain) this.rain.gain.setTargetAtTime(level * 0.16, this.context.currentTime, 0.6);
  }

  /** 每帧都会调用:只在变化时排一次渐变。 */
  purring(on: boolean): void {
    const { context, purr, depth } = this;
    if (on === this.purrs || !context || !purr || !depth) return;
    this.purrs = on;
    // 两者同一时间常数,颤动始终小于底音:增益不会变负,收尾也没有咔嗒声
    const ease = on ? 0.15 : 0.5;
    purr.gain.setTargetAtTime(on ? 1.5 : 0, context.currentTime, ease);
    depth.gain.setTargetAtTime(on ? 1.1 : 0, context.currentTime, ease);
  }

  private burst(seconds: number, type: BiquadFilterType, frequency: number, gain: number, q = 1): void {
    const { context, master, noise } = this;
    if (!this.on || !context || !master || !noise) return;
    const at = context.currentTime;
    const source = new AudioBufferSourceNode(context, { buffer: noise });
    const filter = new BiquadFilterNode(context, { type, frequency, Q: q });
    const envelope = new GainNode(context, { gain });
    envelope.gain.exponentialRampToValueAtTime(0.0001, at + seconds);
    source.connect(filter).connect(envelope).connect(master);
    source.start(at, Math.random() * 3, seconds);
  }

  key(): void {
    this.burst(0.035, "bandpass", 1900 + Math.random() * 900, 0.16, 2.2);
    this.burst(0.05, "lowpass", 320, 0.2);
  }

  click(): void {
    this.burst(0.02, "highpass", 2600, 0.3);
    this.burst(0.06, "bandpass", 700, 0.25, 3);
  }

  paper(strength = 1): void {
    this.burst(0.16 + strength * 0.1, "highpass", 3200, 0.1 * strength);
  }

  /** 瓷杯磕在桌上。 */
  clink(): void {
    this.burst(0.09, "bandpass", 3100, 0.5, 14);
    this.burst(0.14, "bandpass", 1750, 0.35, 10);
  }

  /** 浇水:`delay` 秒后开始,细水声里夹着土里冒泡的咕嘟声。 */
  pour(delay: number, seconds: number): void {
    const { context, master, noise } = this;
    if (!this.on || !context || !master || !noise) return;
    const at = context.currentTime + delay;
    const source = new AudioBufferSourceNode(context, { buffer: noise });
    const filter = new BiquadFilterNode(context, { type: "bandpass", frequency: 2600, Q: 0.8 });
    const envelope = new GainNode(context, { gain: 0 });
    envelope.gain.setValueAtTime(0.0001, at);
    envelope.gain.exponentialRampToValueAtTime(0.09, at + 0.25);
    envelope.gain.setValueAtTime(0.09, at + seconds - 0.3);
    envelope.gain.exponentialRampToValueAtTime(0.0001, at + seconds);
    source.connect(filter).connect(envelope).connect(master);
    source.start(at, 0, seconds);
    for (let t = 0.2; t < seconds; t += 0.09 + Math.random() * 0.13) {
      const pitch = 380 + Math.random() * 420;
      const bubble = new OscillatorNode(context, { frequency: pitch });
      bubble.frequency.setValueAtTime(pitch, at + t);
      bubble.frequency.exponentialRampToValueAtTime(pitch * 1.7, at + t + 0.06);
      const pop = new GainNode(context, { gain: 0 });
      pop.gain.setValueAtTime(0.05, at + t);
      pop.gain.exponentialRampToValueAtTime(0.0001, at + t + 0.07);
      bubble.connect(pop).connect(master);
      bubble.start(at + t);
      bubble.stop(at + t + 0.08);
    }
  }

  /** 拉窗帘:一阵由轻到响再收住的布料声。 */
  curtain(): void {
    const { context, master, noise } = this;
    if (!this.on || !context || !master || !noise) return;
    const at = context.currentTime;
    const source = new AudioBufferSourceNode(context, { buffer: noise });
    const filter = new BiquadFilterNode(context, { type: "bandpass", frequency: 1400, Q: 0.7 });
    filter.frequency.linearRampToValueAtTime(2600, at + 1.1);
    filter.frequency.linearRampToValueAtTime(1100, at + 2.2);
    const envelope = new GainNode(context, { gain: 0.0001 });
    envelope.gain.exponentialRampToValueAtTime(0.14, at + 0.9);
    envelope.gain.exponentialRampToValueAtTime(0.0001, at + 2.2);
    source.connect(filter).connect(envelope).connect(master);
    source.start(at, Math.random(), 2.3);
  }

  /** 猫叫:音高先扬后抑,共振峰由「咪」滑到「嗷」。 */
  meow(): void {
    const { context, master } = this;
    if (!this.on || !context || !master) return;
    const at = context.currentTime;
    const length = 0.5 + Math.random() * 0.2;
    const pitch = 560 + Math.random() * 120;
    const voice = new OscillatorNode(context, { type: "sawtooth", frequency: pitch });
    voice.frequency.linearRampToValueAtTime(pitch * 1.35, at + length * 0.3);
    voice.frequency.exponentialRampToValueAtTime(pitch * 0.8, at + length);
    const mouth = new BiquadFilterNode(context, { type: "bandpass", frequency: 2300, Q: 2.4 });
    mouth.frequency.exponentialRampToValueAtTime(1050, at + length);
    const envelope = new GainNode(context, { gain: 0.0001 });
    envelope.gain.exponentialRampToValueAtTime(0.22, at + 0.07);
    envelope.gain.setValueAtTime(0.22, at + length * 0.55);
    envelope.gain.exponentialRampToValueAtTime(0.0001, at + length);
    voice.connect(mouth).connect(envelope).connect(master);
    voice.start(at);
    voice.stop(at + length);
  }

  thud(): void {
    this.burst(0.12, "lowpass", 180, 0.7);
  }

  dispose(): void {
    this.music.dispose();
    void this.context?.close();
    this.context = null;
  }
}
