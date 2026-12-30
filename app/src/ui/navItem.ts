// 主导航的数据：侧栏、Android 自绘的底部栏与 iOS 的系统标签栏共用。
import type { IconName } from "./icons.gen";
import { uiStrings } from "./strings";
import type { ActionItem } from "./types";

export interface NavItem {
  key: string;
  label: string;
  icon: IconName;
  /** `true` 是圆点；数字显示数量。 */
  badge?: boolean | number;
}

export interface NavProgress {
  /** 属于哪个导航项；底部栏把细线画在它的文字下面。 */
  key: string;
  /** 0-1；null = 总量未知。 */
  value: number | null;
  /** 画面上的文字，如「3 个任务 · 12.4 MB/s」。只有 iOS 的传输胶囊写出来，其余只画细线。 */
  text: string;
  /** 读屏文字，如「3 个任务，12.4 MB/s」。 */
  label: string;
  /** 点按传输胶囊。 */
  onPress: () => void;
}

export interface SideRailProps {
  items: readonly NavItem[];
  /** 当前项的 `key`。 */
  selected: string;
  /** 再点当前项也会回调。 */
  onSelect: (key: string) => void;
  /** 新建按钮的读屏名称；它新建什么随当前页变。 */
  newLabel: string;
  onNew: () => void;
  /** 长按新建按钮的菜单；空或缺省就没有。 */
  newMenu?: readonly ActionItem[];
  /** 有传输且不在下载页时给出总进度。 */
  progress?: NavProgress | null;
  /** 读屏名称：这一组导航。 */
  accessibilityLabel: string;
}

export interface DockProps extends SideRailProps {
  /** 默认 true。多选时传 false；键盘弹出时自己离场。 */
  visible?: boolean;
  /** 停在二级页。iOS 的标签栏随系统转场离场（`NavPage` 的 `hidesBottomBarWhenPushed`），其余平台在这里离场。 */
  pushed?: boolean;
}

/** 角标上的文字；圆点是空串，没有角标是 null。 */
export function badgeText({ badge }: NavItem): string | null {
  if (!badge) return null;
  if (badge === true) return "";
  return badge > 99 ? "99+" : String(badge);
}

/** 读屏名称，带上角标的含义。 */
export function navItemName({ label, badge }: NavItem): string {
  if (!badge) return label;
  return `${label}, ${badge === true ? uiStrings().hasUpdates : badge}`;
}
