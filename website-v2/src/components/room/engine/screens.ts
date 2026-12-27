/** 两块显示器的画面,画在 2D 画布上再贴到屏幕网格。内容随他的状态变化,全部来自仓库数据或仓库里的真实代码。 */
import { CanvasTexture, Mesh, MeshBasicMaterial, SRGBColorSpace, type Texture } from "three";
import type { RoomFrame, RoomPayload } from "@/lib/room";
import { PROMPT, type Line, type Terminal } from "./terminal";

const MAIN = { w: 1366, h: 600 } as const;
const SIDE = { w: 480, h: 844 } as const;
const MONO = '"Geist Mono", ui-monospace, Menlo, monospace';
const CJK = `${MONO}, "PingFang SC", "Noto Sans SC", sans-serif`;
const C = { bg: "#0b0d12", panel: "#10131a", line: "#1d222d", text: "#c3cad8", dim: "#5e6778", blue: "#5b9dff", green: "#55d18b", amber: "#ffb454", red: "#ff6b6b", purple: "#c397ff" } as const;
const TONES: Record<NonNullable<Line["tone"]>, string> = { dim: C.dim, ok: C.green, warn: C.amber, accent: C.blue };

/** 引擎里分段接管的核心思路(精简自仓库) */
const CODE = `/// An idle worker takes half of the slowest segment.
fn steal(&mut self, idle: WorkerId) -> Option<Segment> {
    let victim = self
        .segments
        .iter_mut()
        .filter(|s| s.remaining() > MIN_SPLIT)
        .max_by_key(|s| s.eta(self.now))?;

    // Keep the bytes already in flight on the old socket.
    let middle = victim.cursor + victim.remaining() / 2;
    let tail = victim.split_off(middle.max(victim.in_flight));

    self.owners.insert(tail.id, idle);
    self.events.send(Event::SegmentStolen {
        from: victim.id,
        to: tail.id,
        bytes: tail.len(),
    });
    Some(tail)
}`.split("\n");
const KEYWORD = /^(fn|let|mut|self|Some|Option|impl|pub|return|match|if)$/;

type Context = CanvasRenderingContext2D;

function surface(w: number, h: number): { context: Context; texture: CanvasTexture } {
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

const clip = (c: Context, text: string, width: number): string => {
  if (c.measureText(text).width <= width) return text;
  let cut = text;
  while (cut.length > 1 && c.measureText(`${cut}…`).width > width) cut = cut.slice(0, -1);
  return `${cut}…`;
};

export class Screens {
  private readonly main = surface(MAIN.w, MAIN.h);
  private readonly side = surface(SIDE.w, SIDE.h);
  private readonly materials: MeshBasicMaterial[];
  private frame: RoomFrame | null = null;
  private sinceMain = 1;
  private sinceSide = 9;
  private typed = 40;
  /** 有人坐在他的位置上 */
  seated = false;
  /** 0 = 关屏 */
  power = 1;

  constructor(
    main: Mesh,
    side: Mesh,
    private payload: RoomPayload,
    private readonly terminal: Terminal,
  ) {
    const material = (texture: Texture) => new MeshBasicMaterial({ map: texture });
    this.materials = [material(this.main.texture), material(this.side.texture)];
    main.material = this.materials[0];
    side.material = this.materials[1];
  }

  apply(payload: RoomPayload, frame: RoomFrame): void {
    this.payload = payload;
    this.frame = frame;
    this.sinceSide = 9;
    this.sinceMain = 9;
  }

  /** 他敲了一下键盘:代码多出几个字。 */
  keystroke(): void {
    this.typed += 1;
  }

  touch(): void {
    this.sinceMain = 9;
  }

  update(dt: number, time: number, still: boolean): void {
    this.sinceMain += dt;
    this.sinceSide += dt;
    for (const material of this.materials) material.color.setScalar(this.power * 1.9);
    if (!this.frame) return;
    // 打字时跟手,其余时间每秒几帧足够
    if (this.sinceMain > (this.seated ? 0.05 : 0.14)) {
      this.sinceMain = 0;
      this.drawMain(this.frame, time, still);
      this.main.texture.needsUpdate = true;
    }
    if (this.sinceSide > 1) {
      this.sinceSide = 0;
      this.drawSide(this.frame);
      this.side.texture.needsUpdate = true;
    }
  }

  private drawMain(frame: RoomFrame, time: number, still: boolean): void {
    const { context: c } = this.main;
    c.fillStyle = C.bg;
    c.fillRect(0, 0, MAIN.w, MAIN.h);
    c.textBaseline = "middle";
    c.textAlign = "left";
    if (this.seated) this.drawTerminal(c, time, still);
    else if (frame.mood === "coding") this.drawEditor(c, time);
    else if (frame.mood === "building") this.drawBuild(c, frame, time);
    else if (frame.mood === "phone") this.drawDownloads(c, frame, time);
    else this.drawClock(c, frame);
  }

  private bar(c: Context, title: string): void {
    c.fillStyle = C.panel;
    c.fillRect(0, 0, MAIN.w, 34);
    c.fillStyle = C.line;
    c.fillRect(0, 34, MAIN.w, 1);
    ["#ff5f57", "#febc2e", "#28c840"].forEach((color, i) => {
      c.fillStyle = color;
      c.beginPath();
      c.arc(20 + i * 20, 17, 5.5, 0, Math.PI * 2);
      c.fill();
    });
    c.fillStyle = C.dim;
    c.font = `500 14px ${CJK}`;
    c.textAlign = "center";
    c.fillText(clip(c, title, MAIN.w - 200), MAIN.w / 2, 18);
    c.textAlign = "left";
  }

  private drawTerminal(c: Context, time: number, still: boolean): void {
    this.bar(c, "zsh");
    const size = 26;
    const row = 35;
    const rows = Math.floor((MAIN.h - 60) / row);
    c.font = `450 ${size}px ${CJK}`;
    const { lines, input, composing } = this.terminal;
    const shown = lines.slice(-(rows - 1));
    shown.forEach((line, i) => {
      c.fillStyle = line.tone ? TONES[line.tone] : C.text;
      c.fillText(clip(c, line.text, MAIN.w - 48), 24, 60 + i * row);
    });
    const y = 60 + shown.length * row;
    c.fillStyle = C.green;
    c.fillText(PROMPT, 24, y);
    const x = 24 + c.measureText(PROMPT).width;
    const width = c.measureText(composing).width;
    // 一行放不下就从头裁掉,光标始终留在屏幕里;按码点裁,不切开代理对
    let tail = input;
    while (tail && x + c.measureText(tail).width + width > MAIN.w - 24) tail = tail.slice((tail.codePointAt(0) ?? 0) > 0xffff ? 2 : 1);
    c.fillStyle = C.text;
    c.fillText(tail, x, y);
    let end = x + c.measureText(tail).width;
    if (composing) {
      // 正在拼的字先带下划线显示在光标处
      c.fillStyle = C.dim;
      c.fillText(composing, end, y);
      c.fillRect(end, y + 14, width, 2);
      c.fillStyle = C.text;
      end += width;
    }
    // 暂停时时间不走:光标常亮,免得正好停在灭的半拍
    if (still || Math.floor(time * 1.8) % 2 === 0) c.fillRect(end + 2, y - 12, 11, 24);
  }

  private drawEditor(c: Context, time: number): void {
    this.bar(c, "segment.rs");
    c.fillStyle = C.panel;
    c.fillRect(0, 35, 232, MAIN.h);
    c.font = `450 15px ${MONO}`;
    ["native/engine/src", "  downloader", "    segment.rs", "    pool.rs", "    retry.rs", "  bt", "  hls", "  rss", "  plugin", "  db", "Cargo.toml"].forEach((name, i) => {
      if (i === 2) {
        c.fillStyle = "#1b2433";
        c.fillRect(0, 52 + i * 25, 232, 25);
      }
      c.fillStyle = i === 2 ? C.text : C.dim;
      c.fillText(name, 18, 65 + i * 25);
    });
    const total = CODE.reduce((sum, line) => sum + line.length + 1, 0);
    // 写完一遍后停一会儿,再从头推敲
    let left = Math.min(total, 120 + (this.typed * 2) % (total + 160));
    c.font = `450 19px ${MONO}`;
    const advance = c.measureText("0").width;
    for (const [i, line] of CODE.entries()) {
      if (left <= 0) break;
      const y = 60 + i * 26;
      c.fillStyle = C.dim;
      c.textAlign = "right";
      c.fillText(String(218 + i), 282, y);
      c.textAlign = "left";
      const visible = line.slice(0, left);
      this.drawCode(c, visible, 304, y, advance);
      if (left <= line.length && Math.floor(time * 2) % 2 === 0) {
        c.fillStyle = C.blue;
        c.fillRect(304 + visible.length * advance, y - 11, 2, 22);
      }
      left -= line.length + 1;
    }
    c.fillStyle = "#1a3f8f";
    c.fillRect(0, MAIN.h - 26, MAIN.w, 26);
    c.fillStyle = "#dfe8ff";
    c.font = `500 14px ${CJK}`;
    c.fillText(clip(c, `main   ${this.payload.lastCommit?.headline ?? ""}`, MAIN.w - 220), 16, MAIN.h - 12);
    c.textAlign = "right";
    c.fillText("Rust  UTF-8  LF", MAIN.w - 16, MAIN.h - 12);
    c.textAlign = "left";
  }

  private drawCode(c: Context, line: string, x: number, y: number, advance: number): void {
    const comment = line.indexOf("//");
    const code = comment < 0 ? line : line.slice(0, comment);
    for (const match of code.matchAll(/\w+|[^\w\s]/g)) {
      const [word] = match;
      const next = code[match.index + word.length];
      c.fillStyle = KEYWORD.test(word) ? C.purple : /^[A-Z]/.test(word) ? C.amber : next === "(" ? C.blue : /^\d/.test(word) ? C.green : /\w/.test(word) ? C.text : C.dim;
      c.fillText(word, x + match.index * advance, y);
    }
    if (comment < 0) return;
    c.fillStyle = "#6c8a6f";
    c.fillText(line.slice(comment), x + comment * advance, y);
  }

  private drawBuild(c: Context, frame: RoomFrame, time: number): void {
    this.bar(c, `Actions   ${this.payload.repo.name}`);
    frame.runs.slice(0, 6).forEach((run, i) => {
      const y = 72 + i * 86;
      c.font = `600 21px ${CJK}`;
      c.fillStyle = run.queued ? C.dim : C.amber;
      c.beginPath();
      c.arc(40, y, 7 + (run.queued ? 0 : Math.sin(time * 4 + i) * 1.5), 0, Math.PI * 2);
      c.fill();
      c.fillStyle = C.text;
      c.fillText(clip(c, run.name, 480), 66, y);
      c.font = `450 16px ${CJK}`;
      c.fillStyle = C.dim;
      c.fillText(clip(c, run.title, MAIN.w - 620), 580, y);
      c.fillStyle = C.line;
      c.fillRect(66, y + 26, MAIN.w - 110, 5);
      if (run.queued) return;
      // GitHub 不给进度百分比:只表示在跑,不假装知道还剩多少
      const width = 210;
      const span = MAIN.w - 110 + width;
      const x = ((time * 260 + i * 170) % span) - width;
      c.save();
      c.beginPath();
      c.rect(66, y + 26, MAIN.w - 110, 5);
      c.clip();
      c.fillStyle = C.amber;
      c.fillRect(66 + x, y + 26, width, 5);
      c.restore();
    });
  }

  /** 他玩手机时,电脑在下东西:用的当然是 FluxDown。 */
  private drawDownloads(c: Context, frame: RoomFrame, time: number): void {
    this.bar(c, "FluxDown");
    const files = [
      ["ubuntu-26.10-desktop-amd64.iso", 6.1, 0.021],
      ["blender-5.3.1-macos-arm64.dmg", 0.34, 0.043],
      [`FluxDown-${frame.live ? (this.payload.release?.tag ?? "latest") : "latest"}-macos-arm64.dmg`, 0.05, 0.09],
    ] as const;
    files.forEach(([name, size, speed], i) => {
      const y = 96 + i * 156;
      const progress = (time * speed + i * 0.37) % 1.15;
      const done = Math.min(1, progress);
      c.font = `600 23px ${MONO}`;
      c.fillStyle = C.text;
      c.fillText(clip(c, name, 900), 40, y);
      c.textAlign = "right";
      c.fillStyle = done >= 1 ? C.green : C.dim;
      c.font = `500 19px ${MONO}`;
      c.fillText(done >= 1 ? "Complete" : `${(done * 100).toFixed(1)}%  of ${size} GB`, MAIN.w - 40, y);
      c.textAlign = "left";
      // 多段并行:每段各有自己的前沿
      const segments = 16;
      const width = (MAIN.w - 80 - (segments - 1) * 4) / segments;
      for (let s = 0; s < segments; s++) {
        const lead = Math.min(1, done * (0.75 + 0.5 * (((s * 7 + i * 3) % 11) / 11)) + (done >= 1 ? 1 : 0));
        const x = 40 + s * (width + 4);
        c.fillStyle = C.line;
        c.fillRect(x, y + 32, width, 14);
        c.fillStyle = done >= 1 ? C.green : C.blue;
        c.fillRect(x, y + 32, width * lead, 14);
      }
    });
  }

  private drawClock(c: Context, { hour }: RoomFrame): void {
    c.fillStyle = "#040507";
    c.fillRect(0, 0, MAIN.w, MAIN.h);
    c.fillStyle = "#2b3342";
    c.font = `300 150px ${MONO}`;
    c.textAlign = "center";
    c.fillText(`${String(Math.floor(hour)).padStart(2, "0")}:${String(Math.floor((hour % 1) * 60)).padStart(2, "0")}`, MAIN.w / 2, MAIN.h / 2);
    c.textAlign = "left";
  }

  private drawSide(frame: RoomFrame): void {
    const { context: c } = this.side;
    const { repo, release, languages } = this.payload;
    c.fillStyle = C.bg;
    c.fillRect(0, 0, SIDE.w, SIDE.h);
    c.textBaseline = "alphabetic";
    c.fillStyle = C.dim;
    c.font = `500 19px ${MONO}`;
    c.fillText(clip(c, repo.name, SIDE.w - 48), 24, 48);
    const rows: readonly (readonly [string, string, string])[] = [
      ["stars", String(repo.stars), C.text],
      ["open issues", String(frame.issues.length), C.text],
      ["pull requests", String(frame.prs.length), C.text],
      ["running", String(frame.runs.length), frame.runs.length > 0 ? C.amber : C.dim],
      ["commits today", String(frame.commitsToday), frame.commitsToday > 0 ? C.green : C.dim],
    ];
    rows.forEach(([label, value, color], i) => {
      const y = 128 + i * 98;
      c.fillStyle = color;
      c.font = `500 54px ${MONO}`;
      c.fillText(value, 22, y);
      c.fillStyle = C.dim;
      c.font = `500 17px ${MONO}`;
      c.fillText(label, 24, y + 26);
    });
    let x = 24;
    for (const { color, share } of languages) {
      const width = (SIDE.w - 48) * share;
      c.fillStyle = color;
      c.fillRect(x, SIDE.h - 172, Math.max(1, width - 2), 12);
      x += width;
    }
    c.fillStyle = C.dim;
    c.font = `500 17px ${MONO}`;
    c.fillText(clip(c, languages.slice(0, 3).map(({ name, share }) => `${name} ${Math.round(share * 100)}%`).join("  "), SIDE.w - 48), 24, SIDE.h - 132);
    if (!release) return;
    c.fillStyle = C.blue;
    c.font = `600 40px ${MONO}`;
    c.fillText(clip(c, release.tag, SIDE.w - 48), 24, SIDE.h - 56);
  }

  dispose(): void {
    this.main.texture.dispose();
    this.side.texture.dispose();
    for (const material of this.materials) material.dispose();
  }
}
