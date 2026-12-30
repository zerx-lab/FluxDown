// 文件类型图标：列表里 32 见方、不加底色；详情页头部是 64 的着色图标块，图形 40（DESIGN §2.4）。
import type { JSX } from "nsh";
import { colorScheme, computed, createMotion, Image, untracked, View } from "nsh";
import { type FileKind, fileKindOf, iconVariant } from "../shared/files";
import { duration } from "../theme/tokens";
import { resolveFileIcon } from "./filePacks";
import { Icon } from "./Icon";
import { ICONS, type IconName } from "./icons.gen";

export interface FileIconProps {
  /** 文件名；按完整文件名、扩展名、大类依次匹配。 */
  name: string;
  /** 大类，缺省由扩展名推出；多文件任务传 `directory`。 */
  kind?: FileKind;
  /** 边长，默认 32。 */
  size?: 20 | 24 | 32 | 40;
  /** 单色图标用文件大类的颜色；默认是次文字色。 */
  colored?: boolean;
}

/** 文件大类的颜色，只出现在详情页头部。界面图标是文字色，图标包里的图形靠着色。 */
const KIND_COLORS: Record<FileKind, { tile: string; icon: string }> = {
  video: { tile: "bg-kind-video/15", icon: "text-kind-video tint-kind-video" },
  audio: { tile: "bg-kind-audio/15", icon: "text-kind-audio tint-kind-audio" },
  image: { tile: "bg-kind-image/15", icon: "text-kind-image tint-kind-image" },
  document: { tile: "bg-kind-document/15", icon: "text-kind-document tint-kind-document" },
  directory: { tile: "bg-kind-document/15", icon: "text-kind-document tint-kind-document" },
  archive: { tile: "bg-kind-archive/15", icon: "text-kind-archive tint-kind-archive" },
  application: { tile: "bg-kind-program/15", icon: "text-kind-program tint-kind-program" },
  diskImage: { tile: "bg-kind-program/15", icon: "text-kind-program tint-kind-program" },
  mobile: { tile: "bg-kind-program/15", icon: "text-kind-program tint-kind-program" },
  other: { tile: "bg-muted", icon: "text-muted-foreground tint-muted-foreground" },
};

export function FileIcon(props: FileIconProps): JSX.Element {
  const kind = () => props.kind ?? fileKindOf(props.name);
  const color = () => KIND_COLORS[props.colored ? kind() : "other"].icon;
  const resolved = computed(() => resolveFileIcon(props.name, kind()));
  // 单色图标就是界面图标里的同名图形，直接描边；彩色图标包是整张图。
  const outline = computed(() => {
    const found = resolved();
    return found?.icon.mode === "mask" && found.name in ICONS ? (found.name as IconName) : undefined;
  });
  const picture = computed(() => {
    const found = resolved();
    return found && !outline() ? iconVariant(found.icon, colorScheme() === "dark").dataUrl : undefined;
  });
  return (
    <If
      when={outline()}
      else={
        <Image
          src={picture()}
          class={`shrink-0 ${resolved()?.icon.mode === "mask" ? color() : ""}`}
          style={{ width: props.size ?? 32, height: props.size ?? 32 }}
          accessibilityElementsHidden
        />
      }
    >
      {(name) => <Icon name={name()} size={props.size ?? 32} class={color()} />}
    </If>
  );
}

export type TileBadge = "success" | "error" | "paused";

const BADGES: Record<TileBadge, { icon: IconName; weight: "bold" | "solid"; look: string }> = {
  success: { icon: "check", weight: "bold", look: "bg-success text-card" },
  error: { icon: "x", weight: "bold", look: "bg-destructive text-destructive-foreground" },
  paused: { icon: "pause", weight: "solid", look: "bg-muted-foreground text-card" },
};

export interface FileTileProps extends Pick<FileIconProps, "name" | "kind"> {
  /** 右下角的状态。只作加强，旁边要有同样意思的文字。 */
  badge?: TileBadge;
}

/** 着色图标块，底色按文件大类。放在卡片上，一页最多一个。 */
export function FileTile(props: FileTileProps): JSX.Element {
  // 打开页面时就有的角标直接在位，之后换上的才弹出来。
  const opened = untracked(() => props.badge);
  let changed = false;
  return (
    <View class="shrink-0" accessibilityElementsHidden>
      <View class={`size-16 items-center justify-center rounded-control ${KIND_COLORS[props.kind ?? fileKindOf(props.name)].tile}`}>
        <FileIcon name={props.name} kind={props.kind} size={40} colored />
      </View>
      <Each of={props.badge === undefined ? [] : [props.badge]} key={(badge) => badge}>
        {(badge) => {
          const shown = untracked(badge);
          changed ||= shown !== opened;
          return <Mark badge={shown} pops={changed} />;
        }}
      </Each>
    </View>
  );
}

function Mark(props: { badge: TileBadge; pops: boolean }): JSX.Element {
  const { icon, weight, look } = untracked(() => BADGES[props.badge]);
  const motion = untracked(() => props.pops)
    ? createMotion({ enter: { keyframes: { opacity: [0, 1, 1], scale: [0.4, 1.12, 1] } }, duration: duration.slow, easing: "easeOut" })
    : null;
  return (
    // 与卡片同色的边把角标和图标块隔开。
    <View
      class={`absolute -bottom-1.5 -end-1.5 size-7 items-center justify-center rounded-full border-3 border-card ${look}`}
      style={motion?.style}
    >
      <Icon name={icon} size={14} weight={weight} />
    </View>
  );
}
