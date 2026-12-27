#!/usr/bin/env bun
/**
 * gen-icons.ts — 从 `web/node_modules/lucide-react` 取用到的图标，生成 `app/src/ui/icons.gen.ts`。
 *
 * 用法（仓库根，先在 `web/` 装好依赖）：
 *     bun app/scripts/gen-icons.ts
 *
 * 需要新图标时在 `NAMES` 里加 Lucide 的名称（https://lucide.dev/icons）后重跑，连同生成文件一起提交。
 * 每个图标合成一条 24 × 24 网格上的路径，界面用画布描边，颜色跟随文字色。
 */
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "../..");
const PACKAGE = join(ROOT, "web/node_modules/lucide-react");
const OUT = join(ROOT, "app/src/ui/icons.gen.ts");

const NAMES = `
activity app-window archive arrow-down arrow-down-to-line arrow-left arrow-right arrow-up arrow-up-down at-sign ban
bell bell-ring bookmark box braces captions check chevron-down chevron-left chevron-right chevron-up chevrons-up-down
circle-alert circle-check circle-dashed circle-pause circle-question-mark circle-x clipboard-paste clock cloud
cloud-download cloud-off cloud-upload code copy cpu crown database disc download ellipsis ellipsis-vertical eraser
external-link eye eye-off file file-check file-plus file-text film folder folder-input folder-open folder-output
folder-plus folder-tree folders funnel funnel-x gamepad-2 gauge globe grip-vertical hand hard-drive hat-glasses
history image inbox info key-round languages laptop layers layout-grid library life-buoy link list list-checks list-filter
list-video loader-circle lock log-in log-out magnet mail message-square minus monitor monitor-smartphone moon music
network package-2 package-check package-open palette pause pen pencil play plug plus printer qr-code radio-tower
refresh-cw rotate-ccw rotate-cw rss scan-line search send server settings settings-2 share share-2 shield shield-alert
shield-check shuffle sliders-horizontal smartphone square-check sun tag tags text-search trash-2 triangle-alert type
unlink unplug user-round users-round waypoints webhook wifi-off x zap
`
  .trim()
  .split(/\s+/);

type Attributes = Record<string, string>;
type IconNode = [tag: string, attributes: Attributes][];

const NUMBER = String.raw`[+-]?(?:\d+\.?\d*|\.\d+)`;
const LEADING_MOVE = new RegExp(String.raw`^m\s*(${NUMBER})[\s,]*(${NUMBER})[\s,]*`);

/** 首个 `m` 改成绝对坐标，几段路径才能直接拼接；其后省略了命令的坐标对仍是相对连线。 */
function absoluteStart(d: string): string {
  return d.replace(LEADING_MOVE, (match, x: string, y: string) => {
    const next = d[match.length];
    return `M${x} ${y}${next === undefined || /[a-z]/i.test(next) ? "" : "l"}`;
  });
}

function ellipse(cx: number, cy: number, rx: number, ry: number): string {
  return `M${cx - rx} ${cy}a${rx} ${ry} 0 1 0 ${rx * 2} 0a${rx} ${ry} 0 1 0 ${-rx * 2} 0z`;
}

function rect(x: number, y: number, w: number, h: number, rx: number, ry: number): string {
  if (rx === 0 || ry === 0) return `M${x} ${y}h${w}v${h}h${-w}z`;
  const corner = (dx: number, dy: number) => `a${rx} ${ry} 0 0 1 ${dx} ${dy}`;
  return (
    `M${x + rx} ${y}h${w - 2 * rx}${corner(rx, ry)}v${h - 2 * ry}${corner(-rx, ry)}` +
    `h${2 * rx - w}${corner(-rx, -ry)}v${2 * ry - h}${corner(rx, -ry)}z`
  );
}

function toPath(tag: string, a: Attributes): string {
  const n = (name: string, fallback = "0") => Number(a[name] ?? fallback);
  switch (tag) {
    case "path":
      return absoluteStart(a.d);
    case "circle":
      return ellipse(n("cx"), n("cy"), n("r"), n("r"));
    case "ellipse":
      return ellipse(n("cx"), n("cy"), n("rx"), n("ry"));
    case "rect":
      return rect(n("x"), n("y"), n("width"), n("height"), n("rx", a.ry), n("ry", a.rx));
    case "line":
      return `M${a.x1} ${a.y1}L${a.x2} ${a.y2}`;
    case "polyline":
      return `M${a.points}`;
    case "polygon":
      return `M${a.points}z`;
    default:
      throw new Error(`不认识的图形 <${tag}>`);
  }
}

const { version } = await Bun.file(join(PACKAGE, "package.json")).json();
const entries: string[] = [];
for (const name of [...new Set(NAMES)].sort()) {
  // 要加载哪些模块由 NAMES 决定，写不成静态导入。
  const { __iconNode } = (await import(join(PACKAGE, `dist/esm/icons/${name}.mjs`))) as { __iconNode?: IconNode };
  if (!__iconNode) throw new Error(`「${name}」是别名,请改用 Lucide 的正式名称`);
  const path = __iconNode.map(([tag, attributes]) => toPath(tag, attributes)).join("");
  entries.push(`  ${/^[a-z]+$/.test(name) ? name : JSON.stringify(name)}: ${JSON.stringify(path)},`);
}

await Bun.write(
  OUT,
  `// 由 scripts/gen-icons.ts 生成，不要手改。图形来自 Lucide ${version}（ISC 许可，© Lucide Icons and Contributors）。
// 每个值是 24 × 24 网格上的一条 SVG 路径，只描边。

export const ICONS = {
${entries.join("\n")}
};

export type IconName = keyof typeof ICONS;
`,
);
console.log(`${entries.length} 个图标 -> ${OUT}`);
