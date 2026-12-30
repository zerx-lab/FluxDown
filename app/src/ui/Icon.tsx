// 界面图标：在 24 × 24 网格上描边的 Lucide 路径。颜色取画布的文字色，换主题不必重画。
import type { JSX } from "nsh";
import { Canvas, createMotion, Path2D, untracked, View } from "nsh";
import { duration } from "../theme/tokens";
import { ICONS, type IconName } from "./icons.gen";
import { TONES, type TextTone } from "./Text";

export type IconSize = 14 | 16 | 20 | 22 | 24 | 32 | 40;

export interface IconProps {
  name: IconName;
  /** 边长，默认 24。 */
  size?: IconSize;
  /** 语义色，默认沿用外层文字色。 */
  tone?: TextTone;
  /** 实心小角标里的图形用：14 见方时原来的线宽只有 1 点。`bold` 加粗；`solid` 再填满，只给闭合的图形。 */
  weight?: "bold" | "solid";
  class?: string;
  /** 图标单独表意时给出读屏名称；旁边已有文字时留空，读屏会跳过图标。 */
  accessibilityLabel?: string;
}

const GRID = 24;
const STROKE = 1.75;
const STROKE_BOLD = 3;

/** 解析过的路径，全应用共用。 */
const paths = new Map<IconName, Path2D>();

function pathOf(name: IconName): Path2D {
  let path = paths.get(name);
  if (!path) {
    path = new Path2D(ICONS[name]);
    paths.set(name, path);
  }
  return path;
}

export function Icon(props: IconProps): JSX.Element {
  return (
    <Canvas
      class={`shrink-0 ${TONES[props.tone ?? "inherit"]} ${props.class ?? ""}`}
      style={{ width: props.size ?? GRID, height: props.size ?? GRID }}
      accessible={props.accessibilityLabel !== undefined}
      role={props.accessibilityLabel === undefined ? undefined : "image"}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityElementsHidden={props.accessibilityLabel === undefined}
      draw={(cx, size) => {
        cx.scale(size.width / GRID, size.height / GRID);
        cx.lineWidth = props.weight === "bold" ? STROKE_BOLD : STROKE;
        cx.lineCap = "round";
        cx.lineJoin = "round";
        cx.strokeStyle = "currentColor";
        cx.stroke(pathOf(props.name));
        if (props.weight !== "solid") return;
        cx.fillStyle = "currentColor";
        cx.fill(pathOf(props.name));
      }}
    />
  );
}

/** 换图形时新的那个长出来，如「暂停」变「继续」。列表的行会复用给别的任务，那里用 `Icon`。 */
export function SwapIcon(props: Pick<IconProps, "name" | "size" | "tone"> & { weight?: (name: IconName) => IconProps["weight"] }): JSX.Element {
  const opened = untracked(() => props.name);
  let changed = false;
  return (
    <Each of={[props.name]} key={(name) => name}>
      {(name) => {
        const shown = untracked(name);
        changed ||= shown !== opened;
        const motion = changed
          ? createMotion({ enter: { keyframes: { opacity: [0, 1], scale: [0.5, 1] } }, duration: duration.base, easing: "easeOut" })
          : null;
        return (
          <View style={motion?.style}>
            <Icon name={shown} size={props.size} tone={props.tone} weight={props.weight?.(shown)} />
          </View>
        );
      }}
    </Each>
  );
}
