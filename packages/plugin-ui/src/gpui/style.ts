// 样式引擎，语义与报错对应 gpui-shell 的 style.rs / value.rs。
// 产物是 NSH style 属性；NSH 表达不了的几项用私有键记录，由渲染器换算：
// `lineHeightRatio`（字号倍数）、`whiteSpace`、`lineClamp`、`underline` / `lineThrough`、`textBackgroundColor`、`overflowX` / `overflowY`。
import { NULLARY_STYLES, STYLE_GROUPS } from "./styles.gen";

export type Style = Record<string, unknown>;

export const PARAM_STYLES = [
  "w", "h", "size", "min_w", "min_h", "min_size", "max_w", "max_h", "max_size",
  "p", "px", "py", "pt", "pb", "pl", "pr",
  "m", "mx", "my", "mt", "mb", "ml", "mr",
  "inset", "top", "bottom", "left", "right",
  "gap", "gap_x", "gap_y", "flex_grow", "flex_shrink", "flex_basis",
  "bg", "shadow", "text_color", "text_bg", "text_size", "font_family", "font_weight", "line_height", "opacity",
  "border", "border_t", "border_b", "border_l", "border_r", "border_x", "border_y", "border_color",
  "rounded", "rounded_t", "rounded_b", "rounded_l", "rounded_r", "rounded_tl", "rounded_tr", "rounded_bl", "rounded_br",
] as const;
type ParamStyle = (typeof PARAM_STYLES)[number];

let rem = 16;
export const remSize = (): number => rem;
export function setRemSize(size: number): void {
  if (!Number.isFinite(size) || size <= 0) throw new TypeError("set_rem_size(size) expects a finite, positive number of pixels");
  rem = size;
}

// ── 颜色与背景 ────────────────────────────────────────────────────────────

function describe(value: unknown): string {
  if (value === null || value === undefined) return "nil";
  if (typeof value === "boolean") return `boolean (${value})`;
  if (typeof value === "number") return `number (${value})`;
  if (typeof value === "string") return `string ("${value}")`;
  if (isBackground(value)) return "a Background";
  if (Array.isArray(value)) return "a shadow list";
  return typeof value;
}

function asNumber(value: unknown): number {
  if (typeof value !== "number") throw new Error(`expected a number, got ${describe(value)}`);
  return value;
}

function asString(value: unknown): string {
  if (typeof value !== "string") throw new Error(`expected a string, got ${describe(value)}`);
  return value;
}

/** `#rgb` / `#rrggbb` / `#rrggbbaa` → `#rrggbbaa`。语义色名与源码一样拒绝（从 `cx.theme().colors` 取值）。 */
export function color(value: unknown): string {
  const text = asString(value);
  if (!text.startsWith("#"))
    throw new Error(`\`${text}\` is not a color value; pass a color from \`cx.theme().colors\` or a #rgb, #rrggbb, or #rrggbbaa literal`);
  let hex = text.slice(1).toLowerCase();
  if (!/^([0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/.test(hex))
    throw new Error(`\`${text}\` is not a valid color literal (expected #rgb, #rrggbb or #rrggbbaa)`);
  if (hex.length === 3) hex = hex.replace(/./g, "$&$&");
  return `#${hex.length === 6 ? `${hex}ff` : hex}`;
}

/** 颜色的透明度乘以 `factor`。 */
export function fade(value: string, factor: number): string {
  const hex = color(value);
  const alpha = Math.round(Math.min(1, Math.max(0, factor)) * Number.parseInt(hex.slice(7), 16));
  return hex.slice(0, 7) + alpha.toString(16).padStart(2, "0");
}

export interface BackgroundSpec {
  kind: "solid" | "linear-gradient" | "pattern-slash" | "checkerboard";
  values: string[];
  factor: number;
  colorSpace: "srgb" | "oklab";
}

export interface BackgroundValue extends BackgroundSpec {
  readonly __background: true;
  opacity(factor: number): BackgroundValue;
  color_space(space: string): BackgroundValue;
}

export function isBackground(value: unknown): value is BackgroundValue {
  return typeof value === "object" && value !== null && (value as BackgroundValue).__background === true;
}

/** 背景 → NSH 样式；斜纹与棋盘没有对应能力，按覆盖率折成半透明纯色。 */
export function backgroundStyle(value: unknown): Style {
  if (typeof value === "string") return { backgroundColor: color(value), backgroundImage: undefined };
  if (!isBackground(value)) throw new Error(`expected a color or a Background, got ${describe(value)}`);
  const { kind, values, factor } = value;
  if (kind === "solid") return { backgroundColor: fade(values[0]!, factor), backgroundImage: undefined };
  if (kind === "linear-gradient") {
    const [angle, from, at, to, end] = values as [string, string, string, string, string];
    return {
      backgroundColor: undefined,
      backgroundImage: `linear-gradient(${Number(angle)}deg, ${fade(from, factor)} ${Number(at) * 100}%, ${fade(to, factor)} ${Number(end) * 100}%)`,
    };
  }
  const coverage = kind === "checkerboard" ? 0.5 : Number(values[1]) / (Number(values[1]) + Number(values[2]));
  return { backgroundColor: fade(values[0]!, factor * coverage), backgroundImage: undefined };
}

const SHADOW_FIELDS = ["x", "y", "blur", "spread", "color", "inset"];

function shadows(value: unknown): Style[] {
  if (!Array.isArray(value)) {
    if (typeof value === "object" && value !== null)
      throw new Error('`shadow` expects an array of shadows; wrap a single one in [ ]: shadow([{ y: 1, blur: 2, color: "#00000066" }])');
    throw new Error(`expected an array of shadows, got ${describe(value)}`);
  }
  return value.map((entry: unknown, index) => {
    const fail = (message: string) => new Error(`shadow ${index}: ${message}`);
    if (typeof entry !== "object" || entry === null || Array.isArray(entry))
      throw fail('expected an object like { y: 1, blur: 2, color: "#00000066" }');
    const record = entry as Record<string, unknown>;
    for (const key of Object.keys(record))
      if (!SHADOW_FIELDS.includes(key)) throw fail(`unknown field \`${key}\`; a shadow takes ${SHADOW_FIELDS.join(", ")}`);
    const number = (field: string, nonNegative = false) => {
      const found = record[field];
      if (found === undefined) return 0;
      if (typeof found !== "number" || !Number.isFinite(found) || (nonNegative && found < 0))
        throw fail(`\`${field}\` must be a finite${nonNegative ? ", non-negative" : ""} number of pixels`);
      return found;
    };
    const layer = { x: number("x"), y: number("y"), blur: number("blur", true), spread: number("spread") };
    if (typeof record.color !== "string") throw fail("`color` is required and must be a #rgb, #rrggbb or #rrggbbaa string");
    if (record.inset !== undefined && typeof record.inset !== "boolean") throw fail("`inset` must be a boolean");
    try {
      return { ...layer, color: color(record.color), inset: record.inset === true };
    } catch (error) {
      throw fail((error as Error).message);
    }
  });
}

// ── 长度 ──────────────────────────────────────────────────────────────────

type Length = { unit: "px" | "%"; n: number } | { unit: "auto" };

function parseLength(value: unknown, method: string): Length {
  if (typeof value !== "string") return { unit: "px", n: asNumber(value) };
  const text = value.trim();
  if (text === "auto") return { unit: "auto" };
  const match = /^(.*?)(%|rem|px)$/.exec(text);
  if (!match)
    throw new Error(`\`${method}\` expects a length: a number of pixels, or a string like "50%", "12px", "1rem" or "auto"; got "${text}"`);
  const body = match[1]!.trim();
  const n = Number(body);
  if (body === "" || Number.isNaN(n)) throw new Error(`\`${method}\` could not read a number in the length "${text}"`);
  return match[2] === "%" ? { unit: "%", n } : { unit: "px", n: match[2] === "rem" ? n * rem : n };
}

const out = (length: Length): number | string => (length.unit === "auto" ? "auto" : length.unit === "%" ? `${length.n}%` : length.n);

function definite(value: unknown, method: string): number | string {
  const length = parseLength(value, method);
  if (length.unit === "auto") throw new Error(`\`${method}\` cannot be "auto"; it expects a definite length such as 12 or "50%"`);
  return out(length);
}

function absolute(value: unknown, method: string): number {
  const length = parseLength(value, method);
  if (length.unit !== "px")
    throw new Error(`\`${method}\` expects an absolute length such as 8 or "0.5rem"; percentages and "auto" are not allowed here`);
  return length.n;
}

// ── 参数样式 ──────────────────────────────────────────────────────────────

const EDGES = ["Top", "Right", "Bottom", "Left"] as const;
const SIDES: Record<string, readonly (typeof EDGES)[number][]> = {
  "": EDGES, x: ["Left", "Right"], y: ["Top", "Bottom"], t: ["Top"], b: ["Bottom"], l: ["Left"], r: ["Right"],
};
const CORNERS: Record<string, readonly string[]> = {
  rounded: ["TopLeft", "TopRight", "BottomRight", "BottomLeft"],
  rounded_t: ["TopLeft", "TopRight"],
  rounded_b: ["BottomLeft", "BottomRight"],
  rounded_l: ["TopLeft", "BottomLeft"],
  rounded_r: ["TopRight", "BottomRight"],
  rounded_tl: ["TopLeft"],
  rounded_tr: ["TopRight"],
  rounded_bl: ["BottomLeft"],
  rounded_br: ["BottomRight"],
};
const SIZES: Record<string, readonly string[]> = {
  w: ["width"], h: ["height"], size: ["width", "height"],
  min_w: ["minWidth"], min_h: ["minHeight"], min_size: ["minWidth", "minHeight"],
  max_w: ["maxWidth"], max_h: ["maxHeight"], max_size: ["maxWidth", "maxHeight"],
  inset: ["top", "right", "bottom", "left"], top: ["top"], bottom: ["bottom"], left: ["left"], right: ["right"],
  flex_basis: ["flexBasis"],
};

const each = (keys: readonly string[], value: unknown): Style => Object.fromEntries(keys.map((key) => [key, value]));

function param(name: ParamStyle, value: unknown): Style {
  const size = SIZES[name];
  if (size) return each(size, out(parseLength(value, name)));
  const corners = CORNERS[name];
  if (corners) return each(corners.map((c) => `border${c}Radius`), absolute(value, name));
  const spacing = /^([pm])([xytblr]?)$/.exec(name);
  if (spacing) {
    const prefix = spacing[1] === "p" ? "padding" : "margin";
    const resolved = prefix === "padding" ? definite(value, name) : out(parseLength(value, name));
    return each(SIDES[spacing[2]!]!.map((edge) => prefix + edge), resolved);
  }
  const border = /^border(?:_([xytblr]))?$/.exec(name);
  if (border) return each(SIDES[border[1] ?? ""]!.map((edge) => `border${edge}Width`), absolute(value, name));
  switch (name) {
    case "gap": return each(["columnGap", "rowGap"], definite(value, name));
    case "gap_x": return { columnGap: definite(value, name) };
    case "gap_y": return { rowGap: definite(value, name) };
    case "flex_grow": return { flexGrow: asNumber(value) };
    case "flex_shrink": return { flexShrink: asNumber(value) };
    case "bg": return backgroundStyle(value);
    case "shadow": return { boxShadow: shadows(value) };
    case "text_color": return { color: color(value) };
    case "text_bg": return { textBackgroundColor: color(value) };
    case "border_color": return { borderColor: color(value) };
    case "text_size": return { fontSize: absolute(value, name) };
    case "font_family": return { fontFamily: asString(value) };
    case "opacity": return { opacity: asNumber(value) };
    case "font_weight": {
      const weight = asNumber(value);
      if (!(weight >= 100 && weight <= 900)) throw new Error(`\`${name}\` expects a finite number between 100 and 900; got ${weight}`);
      return { fontWeight: weight };
    }
    case "line_height": {
      // 裸数字是字号倍数；字符串走长度语法。
      if (typeof value === "number") return { lineHeightRatio: value, lineHeight: undefined };
      const resolved = definite(value, name);
      return typeof resolved === "string"
        ? { lineHeightRatio: Number.parseFloat(resolved) / 100, lineHeight: undefined }
        : { lineHeight: resolved, lineHeightRatio: undefined };
    }
    default:
      throw new Error(unknownMessage(name));
  }
}

export function applyParam(name: ParamStyle, value: unknown, target: Style): void {
  if (value === undefined || value === null) throw new Error(missingArgument(name));
  Object.assign(target, param(name, value));
}

// 生成表里的 rem 值随 `set_rem_size` 变化，应用时换算。
const hasRem = STYLE_GROUPS.map((group) => Object.values(group).some((v) => typeof v === "string" && v.endsWith("rem")));

export function applyNullary(index: number, target: Style): void {
  const group = STYLE_GROUPS[index]!;
  if (!hasRem[index]) Object.assign(target, group);
  else
    for (const key in group) {
      const value = group[key];
      target[key] = typeof value === "string" && value.endsWith("rem") ? Number.parseFloat(value) * rem : value;
    }
}

export { NULLARY_STYLES };

// ── 报错 ──────────────────────────────────────────────────────────────────

const knownNames = (): string[] => [...new Set([...Object.keys(NULLARY_STYLES), ...PARAM_STYLES])].sort();

function editDistance(left: string, right: string): number {
  let previous = Array.from({ length: right.length + 1 }, (_, i) => i);
  for (let i = 0; i < left.length; i++) {
    const current = [i + 1];
    for (let j = 0; j < right.length; j++)
      current.push(Math.min(previous[j]! + (left[i] !== right[j] ? 1 : 0), previous[j + 1]! + 1, current[j]! + 1));
    previous = current;
  }
  return previous[right.length]!;
}

export function suggest(name: string): string | undefined {
  const budget = Math.max(2, Math.floor(name.length / 3));
  let best: string | undefined;
  let distance = budget + 1;
  for (const candidate of knownNames()) {
    const d = editDistance(name, candidate);
    if (d < distance) [best, distance] = [candidate, d];
  }
  return best;
}

export function unknownMessage(name: string): string {
  const candidate = suggest(name);
  return candidate ? `unknown style method \`${name}\` (did you mean: ${candidate}?)` : `unknown style method \`${name}\``;
}

function missingArgument(name: string): string {
  const siblings = knownNames()
    .filter((c) => c.startsWith(`${name}_`) && !(PARAM_STYLES as readonly string[]).includes(c))
    .slice(0, 4)
    .map((c) => `\`${c}()\``);
  const message = `\`${name}\` expects 1 argument, got none`;
  return siblings.length ? `${message}; the forms without an argument are ${siblings.join(", ")}` : message;
}
