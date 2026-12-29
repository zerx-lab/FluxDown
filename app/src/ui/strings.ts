// 组件自带的读屏名称与少量固定文字。界面层不依赖 i18n，由外层在启动时注入一次，
// 注入的函数内部调用 `t()`，因此切换语言会随之更新。
import { signal } from "nsh";

export interface UiStrings {
  /** 关闭 Sheet、横幅。 */
  close: string;
  /** 系统操作表的取消。 */
  cancel: string;
  /** 页面返回按钮。 */
  back: string;
  /** 清空输入框。 */
  clear: string;
  /** 搜索框的名称与占位。 */
  search: string;
  /** 搜索没有匹配的选项。 */
  noMatches: string;
  /** 多选完成。 */
  done: string;
  /** 多选标题栏右侧。 */
  selectAll: string;
  deselectAll: string;
  /** 打开操作菜单。 */
  moreActions: string;
  /** 展开原始错误。 */
  details: string;
  /** 步进器与可调控件。 */
  increase: string;
  decrease: string;
  /** 数字输入框的单位选择。 */
  unit: string;
  /** 选时刻：没有设、将要设成的时间、小时与分钟两组。 */
  timeUnset: string;
  setTime: (time: string) => string;
  hour: string;
  minute: string;
  /** 必须有值的数字被清空，没有保存。 */
  numberMissing: string;
  /** 数字超出范围，没有保存。`max` 为 null 时只有下限。 */
  outOfRange: (min: string, max: string | null) => string;
  /** 密码框的显示开关。 */
  showSecret: string;
  hideSecret: string;
  /** 拖动排序把手，以及它的两个替代动作。 */
  reorder: string;
  moveUp: string;
  moveDown: string;
  /** Sheet 顶部的高度把手。 */
  resizeSheet: string;
  /** 正在加载（占位与转圈）。 */
  loading: string;
  /** 导航项上的圆点。 */
  hasUpdates: string;
}

const defaults: UiStrings = {
  close: "关闭",
  cancel: "取消",
  back: "返回",
  clear: "清除",
  search: "搜索",
  noMatches: "没有匹配的选项",
  done: "完成",
  selectAll: "全选",
  deselectAll: "取消全选",
  moreActions: "更多操作",
  details: "详情",
  increase: "增加",
  decrease: "减少",
  unit: "单位",
  timeUnset: "不定时",
  setTime: (time) => `设为 ${time}`,
  hour: "小时",
  minute: "分钟",
  numberMissing: "请填写数字",
  outOfRange: (min, max) => (max === null ? `不能小于 ${min}` : `应在 ${min} 到 ${max} 之间`),
  showSecret: "显示内容",
  hideSecret: "隐藏内容",
  reorder: "调整顺序",
  moveUp: "上移",
  moveDown: "下移",
  resizeSheet: "调整高度",
  loading: "正在加载",
  hasUpdates: "有新内容",
};

const source = signal<() => UiStrings>(() => defaults);

/** 注入组件文字。`read` 在绑定里求值，读到的语言信号变化时文字随之更新。 */
export function setUiStrings(read: () => UiStrings): void {
  source.set(read);
}

/** 当前文字；在 JSX 表达式里调用才会随语言更新。 */
export function uiStrings(): UiStrings {
  return source()();
}
