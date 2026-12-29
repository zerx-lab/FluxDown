// `PathBuilder` / `Background` / `window.paint_path`：记录绘制指令，用 Canvas 画。
import { Canvas, type CanvasRenderingContext2D, type CanvasSize } from "nsh";
import type { Element } from "../element";
import { type BackgroundValue, color, fade, isBackground } from "../style";
import { component, type DrawProps, provide } from "./registry";

type Coordinate = number | { percent: number };
type Command =
  | { op: "move"; to: [Coordinate, Coordinate] }
  | { op: "line"; to: [Coordinate, Coordinate] }
  | { op: "curve"; to: [Coordinate, Coordinate]; control: [Coordinate, Coordinate] }
  | { op: "cubic"; to: [Coordinate, Coordinate]; a: [Coordinate, Coordinate]; b: [Coordinate, Coordinate] }
  | { op: "arc"; radius: [Coordinate, Coordinate]; rotation: number; large: boolean; sweep: boolean; to: [Coordinate, Coordinate] }
  | { op: "close" };

export interface Path {
  readonly __path: true;
  readonly fill: boolean;
  readonly width: number;
  readonly dash: readonly number[];
  readonly commands: readonly Command[];
}

function coordinate(value: unknown): Coordinate {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && /^-?(\d+|\d*\.\d+)%$/.test(value)) return { percent: Number(value.slice(0, -1)) / 100 };
  throw new TypeError(`a path coordinate must be a number of pixels or a percentage; got ${JSON.stringify(value)}`);
}
const point = (x: unknown, y: unknown): [Coordinate, Coordinate] => [coordinate(x), coordinate(y)];

export class PathBuilder {
  private readonly commands: Command[] = [];
  private dash: number[] = [];
  private constructor(
    private readonly filled: boolean,
    private readonly width: number,
  ) {}

  static fill(): PathBuilder {
    return new PathBuilder(true, 0);
  }
  static stroke(width: number): PathBuilder {
    if (typeof width !== "number" || !Number.isFinite(width) || width <= 0) throw new TypeError("PathBuilder.stroke(width) expects a positive number");
    return new PathBuilder(false, width);
  }
  move_to(x: unknown, y: unknown): this {
    this.commands.push({ op: "move", to: point(x, y) });
    return this;
  }
  line_to(x: unknown, y: unknown): this {
    this.commands.push({ op: "line", to: point(x, y) });
    return this;
  }
  curve_to(to_x: unknown, to_y: unknown, control_x: unknown, control_y: unknown): this {
    this.commands.push({ op: "curve", to: point(to_x, to_y), control: point(control_x, control_y) });
    return this;
  }
  cubic_bezier_to(to_x: unknown, to_y: unknown, ax: unknown, ay: unknown, bx: unknown, by: unknown): this {
    this.commands.push({ op: "cubic", to: point(to_x, to_y), a: point(ax, ay), b: point(bx, by) });
    return this;
  }
  arc_to(rx: unknown, ry: unknown, rotation: number, large_arc: boolean, sweep: boolean, to_x: unknown, to_y: unknown): this {
    this.commands.push({ op: "arc", radius: point(rx, ry), rotation: Number(rotation), large: !!large_arc, sweep: !!sweep, to: point(to_x, to_y) });
    return this;
  }
  add_polygon(points: readonly (readonly [unknown, unknown])[], closed = false): this {
    if (!Array.isArray(points)) throw new TypeError("add_polygon(points, closed) expects an array of [x, y] pairs");
    points.forEach(([x, y], i) => this.commands.push(i === 0 ? { op: "move", to: point(x, y) } : { op: "line", to: point(x, y) }));
    if (closed) this.commands.push({ op: "close" });
    return this;
  }
  close(): this {
    this.commands.push({ op: "close" });
    return this;
  }
  dash_array(values: readonly number[]): this {
    if (!Array.isArray(values) || !values.every((v) => typeof v === "number" && v >= 0))
      throw new TypeError("dash_array(values) expects non-negative numbers");
    this.dash = [...values];
    return this;
  }
  build(): Path {
    return { __path: true, fill: this.filled, width: this.width, dash: this.dash, commands: [...this.commands] };
  }
}

interface Stop {
  color: string;
  at: number;
}
function stop(value: unknown, at: number): Stop {
  if (typeof value === "object" && value !== null && "color" in value && "at" in value) return value as Stop;
  return { color: color(value), at };
}

function background(kind: BackgroundValue["kind"], values: string[], factor = 1, colorSpace: "srgb" | "oklab" = "srgb"): BackgroundValue {
  return Object.freeze({
    __background: true as const,
    kind,
    values,
    factor,
    colorSpace,
    opacity(next: number) {
      if (typeof next !== "number" || !Number.isFinite(next) || next < 0) throw new TypeError("background opacity must be finite and non-negative");
      return background(kind, values, factor * next, colorSpace);
    },
    color_space(space: string) {
      if (space !== "srgb" && space !== "oklab") throw new TypeError("background color_space must be srgb or oklab");
      return background(kind, values, factor, space);
    },
  });
}

const positive = (value: unknown, name: string): string => {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) throw new TypeError(`${name} must be a finite positive number`);
  return String(value);
};

export const Background = {
  solid: (value: unknown) => background("solid", [color(value)]),
  stop(value: unknown, percentage: unknown): Stop {
    if (typeof percentage !== "number" || !Number.isFinite(percentage)) throw new TypeError("background stop percentage must be finite");
    return { color: color(value), at: percentage };
  },
  linear_gradient(angle: unknown, from: unknown, to: unknown) {
    if (typeof angle !== "number" || !Number.isFinite(angle)) throw new TypeError("linear_gradient angle must be finite");
    const a = stop(from, 0);
    const b = stop(to, 1);
    return background("linear-gradient", [String(angle), a.color, String(a.at), b.color, String(b.at)]);
  },
  pattern_slash: (value: unknown, width: unknown, interval: unknown) =>
    background("pattern-slash", [color(value), positive(width, "pattern_slash width"), positive(interval, "pattern_slash interval")]),
  checkerboard: (value: unknown, size: unknown) => background("checkerboard", [color(value), positive(size, "checkerboard size")]),
};

/** SVG 弧段（端点参数）→ 圆心参数，见 SVG 1.1 附录 F.6。 */
function arc(cx: CanvasRenderingContext2D, from: [number, number], c: Extract<Command, { op: "arc" }>, rx: number, ry: number, to: [number, number]): void {
  if (rx === 0 || ry === 0) return cx.lineTo(to[0], to[1]);
  const phi = (c.rotation * Math.PI) / 180;
  const cos = Math.cos(phi);
  const sin = Math.sin(phi);
  const dx = (from[0] - to[0]) / 2;
  const dy = (from[1] - to[1]) / 2;
  const x = cos * dx + sin * dy;
  const y = -sin * dx + cos * dy;
  rx = Math.abs(rx);
  ry = Math.abs(ry);
  const scale = Math.sqrt((x * x) / (rx * rx) + (y * y) / (ry * ry));
  if (scale > 1) {
    rx *= scale;
    ry *= scale;
  }
  const num = rx * rx * ry * ry - rx * rx * y * y - ry * ry * x * x;
  const den = rx * rx * y * y + ry * ry * x * x;
  const k = (c.large === c.sweep ? -1 : 1) * Math.sqrt(Math.max(0, den === 0 ? 0 : num / den));
  const ox = (k * rx * y) / ry;
  const oy = (-k * ry * x) / rx;
  const start = Math.atan2((y - oy) / ry, (x - ox) / rx);
  const end = Math.atan2((-y - oy) / ry, (-x - ox) / rx);
  cx.ellipse(cos * ox - sin * oy + (from[0] + to[0]) / 2, sin * ox + cos * oy + (from[1] + to[1]) / 2, rx, ry, phi, start, end, !c.sweep);
}

function trace(cx: CanvasRenderingContext2D, path: Path, size: CanvasSize): void {
  const x = (v: Coordinate) => (typeof v === "number" ? v : v.percent * size.width);
  const y = (v: Coordinate) => (typeof v === "number" ? v : v.percent * size.height);
  const at = (p: [Coordinate, Coordinate]): [number, number] => [x(p[0]), y(p[1])];
  let current: [number, number] = [0, 0];
  cx.beginPath();
  for (const c of path.commands) {
    if (c.op === "close") {
      cx.closePath();
      continue;
    }
    const to = at(c.to);
    if (c.op === "move") cx.moveTo(...to);
    else if (c.op === "line") cx.lineTo(...to);
    else if (c.op === "curve") cx.quadraticCurveTo(...at(c.control), ...to);
    else if (c.op === "cubic") cx.bezierCurveTo(...at(c.a), ...at(c.b), ...to);
    else arc(cx, current, c, x(c.radius[0]), y(c.radius[1]), to);
    current = to;
  }
}

function paint(cx: CanvasRenderingContext2D, path: Path, fill: BackgroundValue, size: CanvasSize): void {
  const [first] = fill.values;
  trace(cx, path, size);
  let style: unknown = fade(first!, fill.factor);
  if (fill.kind === "linear-gradient") {
    const [angle, from, at, to, end] = fill.values as [string, string, string, string, string];
    // CSS 的角度：0 向上，顺时针。
    const radians = (Number(angle) * Math.PI) / 180;
    const half = (Math.abs(size.width * Math.sin(radians)) + Math.abs(size.height * Math.cos(radians))) / 2;
    const dx = Math.sin(radians) * half;
    const dy = -Math.cos(radians) * half;
    const gradient = cx.createLinearGradient(size.width / 2 - dx, size.height / 2 - dy, size.width / 2 + dx, size.height / 2 + dy);
    const clamp = (v: number) => Math.min(1, Math.max(0, v));
    gradient.addColorStop(clamp(Number(at)), fade(from, fill.factor));
    gradient.addColorStop(clamp(Number(end)), fade(to, fill.factor));
    style = gradient;
  }
  if (!path.fill) {
    cx.strokeStyle = style as string;
    cx.lineWidth = path.width;
    cx.setLineDash([...path.dash]);
    cx.stroke();
    return;
  }
  if (fill.kind === "solid" || fill.kind === "linear-gradient") {
    cx.fillStyle = style as string;
    cx.fill();
    return;
  }
  cx.save();
  cx.clip();
  if (fill.kind === "checkerboard") {
    const cell = Number(fill.values[1]);
    cx.fillStyle = style as string;
    for (let row = 0; row * cell < size.height; row++)
      for (let col = row % 2; col * cell < size.width; col += 2) cx.fillRect(col * cell, row * cell, cell, cell);
  } else {
    const width = Number(fill.values[1]);
    const step = width + Number(fill.values[2]);
    cx.strokeStyle = style as string;
    cx.lineWidth = width;
    cx.beginPath();
    for (let offset = -size.height; offset < size.width; offset += step) {
      cx.moveTo(offset, size.height);
      cx.lineTo(offset + size.height, 0);
    }
    cx.stroke();
  }
  cx.restore();
}

function PathView(props: DrawProps) {
  return (
    <Canvas
      {...props.frame.events}
      testID={props.frame.testID}
      style={{ flexShrink: 1, ...props.frame.style }}
      draw={(cx: CanvasRenderingContext2D, size: CanvasSize) => {
        const node = props.node();
        paint(cx, node.props.path as Path, node.props.background as BackgroundValue, size);
      }}
    />
  );
}

const canvas = component("kit.paint_path", { draw: PathView });

export function paintPath(path: unknown, fill: unknown): Element {
  if (!(typeof path === "object" && path !== null && (path as Path).__path))
    throw new TypeError("window.paint_path(path, background) expects a Path built by PathBuilder");
  const element = canvas();
  element.node.props.path = path;
  element.node.props.background = isBackground(fill) ? fill : Background.solid(fill);
  return element;
}

provide("gpui-kit", { PathBuilder, Background });
