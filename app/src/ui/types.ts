// 组件之间共用的类型。
import type { IconName } from "./icons.gen";

export type { IconName };

/** 连接、任务等对象的状态；颜色之外总有图形或文字。 */
export type StatusTone = "active" | "success" | "warning" | "error" | "idle" | "busy";

/** 按钮形式的动作（横幅、空状态）。 */
export interface ButtonAction {
  /** 动词开头。 */
  label: string;
  onPress: () => void;
  icon?: IconName;
  busy?: boolean;
  disabled?: boolean;
}

/** 菜单里的一项动作。 */
export interface ActionItem {
  id: string;
  label: string;
  onSelect: () => void;
  icon?: IconName;
  /** 第二行：当前值，或不可用的原因。 */
  detail?: string;
  destructive?: boolean;
  /** 不可用的项必须在 `detail` 写明原因，否则不要给出这一项。 */
  disabled?: boolean;
  /** 给出后成为可勾选的项。 */
  checked?: boolean;
}

/** `"divider"` 把菜单分段。 */
export type ActionEntry = ActionItem | "divider";

/** 标题栏上的按钮：页面的 `actions`，面板的 `leading` 与 `trailing`。iOS 由系统标题栏绘制，所以是数据，不是元素。 */
export interface BarAction {
  /** 同一条标题栏里唯一；界面测试也用它选中。 */
  id: string;
  /** 没有时显示 `label` 的文字。 */
  icon?: IconName;
  /** 有图标时是读屏名称。 */
  label: string;
  /** 给出 `menu` 时不用。 */
  onPress?: () => void;
  /** 点按弹出的菜单。 */
  menu?: readonly ActionEntry[];
  /** 角上的圆点，含义写进 `label`。 */
  dot?: boolean;
  /** 开关式按钮已打开。 */
  selected?: boolean;
  disabled?: boolean;
  /** 正在处理，不可按。 */
  busy?: boolean;
}
