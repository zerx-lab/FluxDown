// 文字样式继承：gpui 的文字样式沿树向下级联，NSH 不级联，这里手工传给每个 Text。
import type { Style } from "../style";

const TEXT_KEYS: Readonly<Record<string, true>> = {
  color: true, fontSize: true, fontWeight: true, fontFamily: true, fontStyle: true, lineHeight: true, lineHeightRatio: true,
  textAlign: true, whiteSpace: true, lineClamp: true, textOverflow: true, underline: true, lineThrough: true,
  textDecorationColor: true, textDecorationStyle: true, textBackgroundColor: true,
};

export function splitStyle(style: Style | undefined): { box: Style; text: Style } {
  const box: Style = {};
  const text: Style = {};
  if (style) for (const key in style) (TEXT_KEYS[key] ? text : box)[key] = style[key];
  return { box, text };
}

export function hasText(style: Style | undefined): boolean {
  if (style) for (const key in style) if (TEXT_KEYS[key]) return true;
  return false;
}

/** gpui 的默认行高：`phi()` 倍字号。 */
export const DEFAULT_LINE_HEIGHT = 1.618034;

/** 级联结果 → NSH Text 的样式。 */
export function textStyle(ink: Style): Style {
  const { lineHeightRatio, lineClamp, whiteSpace, underline, lineThrough, textBackgroundColor, ...rest } = ink;
  const out: Style = rest;
  const size = typeof out.fontSize === "number" ? out.fontSize : 16;
  // 与 gpui 一致按整像素取行高；脚本或组件给了值就按给的来。
  if (typeof lineHeightRatio === "number") out.lineHeight = Math.round(lineHeightRatio * size);
  else if (out.lineHeight === undefined) out.lineHeight = Math.round(DEFAULT_LINE_HEIGHT * size);
  if (typeof lineClamp === "number") out.numberOfLines = lineClamp;
  else if (whiteSpace === "nowrap") out.numberOfLines = 1;
  if (textBackgroundColor !== undefined) out.backgroundColor = textBackgroundColor;
  if (underline || lineThrough)
    out.textDecorationLine = underline && lineThrough ? "underline line-through" : underline ? "underline" : "line-through";
  return out;
}
