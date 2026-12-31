/**
 * 新年主题的首屏烟花:火星从汇聚焦点升空,在标题两侧绽放;按下空白处就地绽放,随后炸开几朵小的。
 *
 * 每颗火星沿球面随机方向飞出,受空气阻力减速、受重力下坠,拖尾由亮到暗,熄灭前闪烁。
 * 位置是年龄的闭式解(线性阻力),不逐帧积分也不存轨迹:`dt = 0` 的静帧(减少动态效果)同样画得完整。
 */
import { StrokeBatch, clamp01, rgba, smoothstep, type Palette, type Rgb } from "../../scripts/particle-stage";

type Tint = "accent" | "cyan";

interface Star {
  /** 满速飞行的位移(px),即初速度 / 阻力 */
  dx: number;
  dy: number;
  life: number;
  phase: number;
  tint: Tint;
}

interface Burst {
  x: number;
  y: number;
  radius: number;
  /** 垂柳:金色长拖尾,缓缓垂落 */
  willow: boolean;
  tint: Tint;
  stars: Star[];
  /** 负数 = 尚未引爆 */
  age: number;
}

interface Shell {
  x: number;
  y: number;
  radius: number;
  age: number;
}

const RED: Rgb = [255, 66, 48];
const GOLD: Rgb = [255, 196, 92];
const HOT: Rgb = [255, 244, 214];
const EMBER: Rgb = [214, 84, 30];
/** 合批按调色板取色:accent = 红,cyan = 金,fg = 炽白,subtle = 余烬 */
const COLORS: Palette = { accent: RED, cyan: GOLD, fg: HOT, subtle: EMBER, bg: [0, 0, 0], dark: true, festive: true };

const TAU = Math.PI * 2;
const RISE = 0.85;
const LIFE = 3.2;
const TRAIL = 7;
const MAX_BURSTS = 14;

export class Fireworks {
  private bursts: Burst[] = [];
  private shells: Shell[] = [];
  private width = 0;
  private height = 0;
  private wait = 1.2;
  private left = true;
  private seeded = false;

  private readonly thin = new StrokeBatch(1);
  private readonly thick = new StrokeBatch(1.7);
  private readonly heads = new StrokeBatch(2.4);

  resize(width: number, height: number) {
    this.height = height;
    // 只有高度变化(角标换行、字体加载)时不打断正在放的烟花
    if (width === this.width) return;
    this.width = width;
    this.bursts = [];
    this.shells = [];
    this.seeded = false;
  }

  /** 指针按下:一朵大的立即绽放,周围随后炸开三朵小的 */
  press(x: number, y: number) {
    const radius = this.size(1.15);
    this.explode(x, y, radius);
    const turn = Math.random() * TAU;
    for (let i = 0; i < 3; i++) {
      const a = turn + (i / 3) * TAU + Math.random() * 0.6;
      const reach = radius * (0.65 + Math.random() * 0.35);
      this.explode(x + Math.cos(a) * reach, y + Math.sin(a) * reach * 0.8, radius * 0.4, -0.28 - i * 0.13);
    }
  }

  frame(ctx: CanvasRenderingContext2D, dt: number, fromX: number, fromY: number) {
    if (!this.width) return;
    if (!this.seeded) this.seed();

    this.wait -= dt;
    if (this.wait <= 0) {
      this.wait = 1.1 + Math.random() * 1.2;
      this.launch();
    }
    for (const s of this.shells) {
      s.age += dt;
      if (s.age >= RISE) this.explode(s.x, s.y, s.radius);
    }
    this.shells = this.shells.filter((s) => s.age < RISE);
    for (const b of this.bursts) b.age += dt;
    this.bursts = this.bursts.filter((b) => b.age < LIFE);

    ctx.globalCompositeOperation = "lighter";
    for (const s of this.shells) this.drawShell(s, fromX, fromY);
    for (const b of this.bursts) if (b.age >= 0) this.drawBurst(ctx, b);
    this.thin.flush(ctx);
    this.thick.flush(ctx);
    this.heads.flush(ctx);
    ctx.globalCompositeOperation = "source-over";
  }

  private size(scale: number) {
    return Math.min(150, Math.max(64, this.width * 0.115)) * scale;
  }

  private explode(x: number, y: number, radius: number, age = 0) {
    if (this.bursts.length >= MAX_BURSTS) this.bursts.shift();
    const willow = radius > 80 && Math.random() < 0.3;
    const tint: Tint = willow || Math.random() < 0.45 ? "cyan" : "accent";
    const inner: Tint = tint === "cyan" ? "accent" : "cyan";
    const count = Math.round(36 + radius * 0.75);
    const stars = Array.from({ length: count }, (_, i): Star => {
      // 球面均匀取向投影到屏幕:边缘自然更密,中间也有迎面飞来的
      const a = Math.random() * TAU;
      const z = Math.random() * 2 - 1;
      const core = !willow && i % 3 === 0;
      const reach = radius * Math.sqrt(1 - z * z) * (core ? 0.42 + Math.random() * 0.16 : 0.86 + Math.random() * 0.22);
      return {
        dx: Math.cos(a) * reach,
        dy: Math.sin(a) * reach,
        life: (willow ? 2.3 : 1.5) + Math.random() * 0.85,
        phase: Math.random() * TAU,
        tint: core ? inner : tint,
      };
    });
    this.bursts.push({ x, y, radius, willow, tint, stars, age });
  }

  /** 开场:两侧各一大一小,已经绽开 */
  private seed() {
    this.seeded = true;
    const { width: w, height: h } = this;
    this.explode(w * 0.155, h * 0.29, this.size(1), 0.55);
    this.explode(w * 0.85, h * 0.25, this.size(0.95), 0.4);
    this.explode(w * 0.07, h * 0.62, this.size(0.45), 0.45);
    this.explode(w * 0.92, h * 0.58, this.size(0.5), 0.3);
  }

  /** 左右交替;靠近正文高度时只放小朵并贴边,不压住文字 */
  private launch() {
    const low = Math.random() < 0.3;
    const inset = this.width * (low ? 0.05 + Math.random() * 0.04 : 0.09 + Math.random() * 0.1);
    this.left = !this.left;
    this.shells.push({
      x: this.left ? inset : this.width - inset,
      y: this.height * (low ? 0.5 + Math.random() * 0.2 : 0.14 + Math.random() * 0.22),
      radius: this.size(low ? 0.4 + Math.random() * 0.15 : 0.8 + Math.random() * 0.4),
      age: 0,
    });
  }

  private drawShell(s: Shell, fromX: number, fromY: number) {
    let px = 0;
    let py = 0;
    for (let i = 0; i <= 9; i++) {
      const t = Math.max(0, s.age - i * 0.022) / RISE;
      const x = fromX + (s.x - fromX) * t + Math.sin(t * 22) * 1.5;
      const y = fromY + (s.y - fromY) * (1 - (1 - t) ** 2);
      if (i === 0) this.heads.dot(COLORS, "fg", 1, x, y);
      else (i < 4 ? this.thick : this.thin).line(COLORS, i < 4 ? "cyan" : "subtle", 0.9 * (1 - i / 10), px, py, x, y);
      px = x;
      py = y;
    }
  }

  private drawBurst(ctx: CanvasRenderingContext2D, b: Burst) {
    this.drawLight(ctx, b);

    const drag = b.willow ? 2.1 : 2.9;
    const gravity = b.willow ? 105 : 80;
    const step = b.willow ? 0.075 : 0.034;
    // 阻力与重力对同一朵里的火星相同:每个拖尾时刻只算一次
    const spread: number[] = [];
    const fall: number[] = [];
    for (let k = 0; k <= TRAIL; k++) {
      const t = Math.max(0, b.age - k * step);
      const e = 1 - Math.exp(-drag * t);
      spread.push(e);
      fall.push((gravity / drag) * (t - e / drag));
    }

    for (const s of b.stars) {
      const left = 1 - b.age / s.life;
      if (left <= 0) continue;
      const twinkle = left < 0.45 ? 0.55 + 0.45 * Math.sin(b.age * 26 + s.phase) : 1;
      const alpha = smoothstep(0, 0.4, left) * twinkle;
      const tint = left < 0.3 ? "subtle" : s.tint;
      let px = b.x + s.dx * (spread[0] ?? 0);
      let py = b.y + s.dy * (spread[0] ?? 0) + (fall[0] ?? 0);
      // 刚炸开时炽白,随后才显出颜色
      this.heads.dot(COLORS, b.age < 0.22 || (left < 0.45 && twinkle > 0.93) ? "fg" : tint, alpha, px, py);
      for (let k = 1; k <= TRAIL; k++) {
        const x = b.x + s.dx * (spread[k] ?? 0);
        const y = b.y + s.dy * (spread[k] ?? 0) + (fall[k] ?? 0);
        const taper = (1 - k / (TRAIL + 1)) ** 1.4;
        (k < 3 ? this.thick : this.thin).line(COLORS, k > 5 ? "subtle" : tint, alpha * taper * 0.85, px, py, x, y);
        px = x;
        py = y;
      }
    }
  }

  /** 引爆瞬间的亮芯,与照亮周围夜空的余光 */
  private drawLight(ctx: CanvasRenderingContext2D, b: Burst) {
    const flash = clamp01(1 - b.age / 0.28) ** 2;
    const glow = 0.24 * Math.exp(-1.9 * b.age);
    const r = b.radius * 1.5;
    const tint = b.tint === "cyan" ? GOLD : RED;
    const light = ctx.createRadialGradient(b.x, b.y, 0, b.x, b.y, r);
    light.addColorStop(0, rgba(HOT, Math.min(1, glow * 0.6 + flash * 0.9)));
    light.addColorStop(0.14, rgba(tint, glow + flash * 0.45));
    light.addColorStop(0.5, rgba(tint, glow * 0.35));
    light.addColorStop(1, rgba(tint, 0));
    ctx.fillStyle = light;
    ctx.fillRect(b.x - r, b.y - r, r * 2, r * 2);
  }
}
