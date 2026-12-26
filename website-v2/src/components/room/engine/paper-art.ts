/** 纸面印刷:远处共用一张小图集,拿到眼前的那张单独画成高清。 */
import { CanvasTexture, SRGBColorSpace } from "three";
import type { IssueKind, RoomIssue } from "@/lib/room";

export const ATLAS = { cols: 18, rows: 13, size: 2048 } as const;
const PAGE = { w: 1024, h: 1448 } as const;
const PAPER = "#dedad0";
const INK = "#24262b";
const FADED = "#8b8a86";
const STAMP: Record<IssueKind, string> = { bug: "#b3261e", idea: "#1d4fb8", other: "#55585e" };
const SANS = '"Geist", system-ui, "PingFang SC", "Noto Sans SC", sans-serif';
const MONO = '"Geist Mono", ui-monospace, Menlo, monospace';

export interface PageCopy {
  kind: Record<IssueKind, string>;
  open: string;
  /** 例:「3 天前提出 · 4 条评论」 */
  meta(issue: RoomIssue): string;
}

function canvas(w: number, h: number): CanvasRenderingContext2D {
  const element = document.createElement("canvas");
  element.width = w;
  element.height = h;
  const context = element.getContext("2d");
  if (!context) throw new Error("2D canvas unavailable");
  return context;
}

/** 按字符断行:标题里中英混排,且可能是没有空格的长串。 */
export function wrap(text: string, width: number, lines: number, measure: (s: string) => number): string[] {
  const out: string[] = [];
  let line = "";
  for (const piece of text.match(/[\x21-\x7e]+|\s+|[^\x21-\x7e\s]/gu) ?? []) {
    let rest = piece;
    if (measure(line + rest) > width && line.trim()) {
      out.push(line.trimEnd());
      line = "";
      rest = rest.trimStart();
    }
    // 单词本身比一行还长:硬切
    while (rest && measure(rest) > width) {
      let n = rest.length - 1;
      while (n > 1 && measure(rest.slice(0, n)) > width) n -= 1;
      out.push(rest.slice(0, n));
      rest = rest.slice(n);
    }
    line += rest;
  }
  if (line.trim()) out.push(line.trimEnd());
  if (out.length <= lines) return out;
  const kept = out.slice(0, lines);
  let last = kept[lines - 1];
  while (last.length > 1 && measure(`${last}…`) > width) last = last.slice(0, -1);
  kept[lines - 1] = `${last}…`;
  return kept;
}

/** 整张图集一次上传约 16 MB:回放时 issue 成批出现,攒一攒再传 */
const UPLOAD_EVERY = 0.4;

/** 远处看的小页:标题是真的,正文只是几行印刷痕迹。 */
export class PageAtlas {
  private dirty = false;
  private since = UPLOAD_EVERY;
  readonly texture: CanvasTexture;
  private readonly context = canvas(ATLAS.size, ATLAS.size);

  constructor() {
    this.context.fillStyle = PAPER;
    this.context.fillRect(0, 0, ATLAS.size, ATLAS.size);
    this.texture = new CanvasTexture(this.context.canvas);
    this.texture.colorSpace = SRGBColorSpace;
    this.texture.flipY = false;
    this.texture.anisotropy = 8;
  }

  draw(cell: number, issue: RoomIssue): void {
    const { context: c } = this;
    const w = ATLAS.size / ATLAS.cols;
    const h = ATLAS.size / ATLAS.rows;
    const x = (cell % ATLAS.cols) * w;
    const y = Math.floor(cell / ATLAS.cols) * h;
    c.fillStyle = PAPER;
    c.fillRect(x, y, w, h);
    c.fillStyle = STAMP[issue.kind];
    c.fillRect(x + 9, y + 10, 26, 5);
    c.textBaseline = "alphabetic";
    c.textAlign = "left";
    c.fillStyle = INK;
    c.font = `600 13px ${MONO}`;
    c.fillText(`#${issue.n}`, x + 9, y + 31);
    c.font = `600 9px ${SANS}`;
    const lines = wrap(issue.title, w - 18, 4, (s) => c.measureText(s).width);
    lines.forEach((line, i) => c.fillText(line, x + 9, y + 45 + i * 11));
    c.fillStyle = "#b7b3a9";
    for (let row = 0; y + 100 + row * 7 < y + h - 12; row++) c.fillRect(x + 9, y + 98 + row * 7, (w - 18) * (0.55 + 0.45 * (((issue.n * 7 + row * 13) % 10) / 10)), 2);
    this.dirty = true;
  }

  flush(dt: number): void {
    this.since += dt;
    if (!this.dirty || this.since < UPLOAD_EVERY) return;
    this.dirty = false;
    this.since = 0;
    this.texture.needsUpdate = true;
  }
}

/** 拿在手里读的那一张。 */
export class ReadingPage {
  readonly texture: CanvasTexture;
  private readonly context = canvas(PAGE.w, PAGE.h);

  constructor() {
    this.texture = new CanvasTexture(this.context.canvas);
    this.texture.colorSpace = SRGBColorSpace;
    this.texture.flipY = false;
    this.texture.anisotropy = 8;
  }

  draw(issue: RoomIssue, repo: string, copy: PageCopy): void {
    const { context: c } = this;
    const color = STAMP[issue.kind];
    const left = 92;
    const width = PAGE.w - left * 2;
    c.setTransform(1, 0, 0, 1, 0, 0);
    c.fillStyle = PAPER;
    c.fillRect(0, 0, PAGE.w, PAGE.h);
    c.textBaseline = "alphabetic";
    c.textAlign = "left";
    c.fillStyle = FADED;
    c.font = `500 26px ${MONO}`;
    c.fillText(repo, left, 118);
    c.textAlign = "right";
    c.fillText(new Date(issue.openedAt).toISOString().slice(0, 10), PAGE.w - left, 118);
    c.textAlign = "left";
    c.fillStyle = INK;
    c.fillRect(left, 146, width, 3);
    c.font = `600 132px ${MONO}`;
    c.fillText(`#${issue.n}`, left - 6, 306);

    c.font = `600 58px ${SANS}`;
    const lines = wrap(issue.title, width, 7, (s) => c.measureText(s).width);
    lines.forEach((line, i) => c.fillText(line, left, 420 + i * 78));

    const below = 420 + lines.length * 78;
    c.fillStyle = FADED;
    c.font = `450 30px ${SANS}`;
    c.fillText(copy.meta(issue), left, below + 14);

    // 编号的二进制打孔:左到右是低位到高位
    c.fillStyle = INK;
    for (let bit = 0; bit < 14; bit++) {
      const x = left + bit * 34 + 10;
      c.beginPath();
      c.arc(x, PAGE.h - 112, (issue.n >> bit) & 1 ? 10 : 3, 0, Math.PI * 2);
      c.fill();
    }

    // 印章
    c.save();
    c.translate(PAGE.w - 250, PAGE.h - 250);
    c.rotate(-0.13);
    c.strokeStyle = c.fillStyle = color;
    c.globalAlpha = 0.82;
    c.lineWidth = 7;
    c.strokeRect(-165, -72, 330, 144);
    c.textAlign = "center";
    c.font = `700 56px ${SANS}`;
    c.fillText(copy.kind[issue.kind], 0, 4, 300);
    c.font = `600 27px ${MONO}`;
    c.fillText(copy.open, 0, 48, 300);
    c.restore();
    this.texture.needsUpdate = true;
  }
}
