// 着色图标：以 tintColor 上色，跟随主题。图标内联在代码里：SDK 以源码形式提供这些控件，
// 而 NSH 应用不能引用自己目录之外的资源文件。
import { Image } from "nsh";

const HEAD =
  '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">';
const svg = (body: string): string => `data:image/svg+xml,${encodeURIComponent(`${HEAD}${body}</svg>`)}`;

export const ICONS = {
  check: svg('<path d="M20 6 9 17l-5-5"/>'),
  chevronDown: svg('<path d="m6 9 6 6 6-6"/>'),
  circleCheck: svg('<circle cx="12" cy="12" r="10"/><path d="m9 12 2 2 4-4"/>'),
  circleX: svg('<circle cx="12" cy="12" r="10"/><path d="m15 9-6 6M9 9l6 6"/>'),
  info: svg('<circle cx="12" cy="12" r="10"/><path d="M12 16v-4M12 8h.01"/>'),
  triangleAlert: svg('<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3M12 9v4M12 17h.01"/>'),
};

export function Icon(props: { name: keyof typeof ICONS; color: string; size?: number }) {
  return (
    <Image
      src={ICONS[props.name]}
      accessibilityElementsHidden
      style={{ width: props.size ?? 16, height: props.size ?? 16, flexShrink: 0, tintColor: props.color }}
    />
  );
}
