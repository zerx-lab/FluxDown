// 页面与外层的约定：`Page` 收什么，导航栈、双栏给页面什么。两端的画法共用。
import type { JSX } from "nsh";
import { context } from "nsh";
import type { UseFieldDraft } from "./draft";
import type { ScrollMemory } from "./pageScroll";
import type { BarAction } from "./types";

export interface PageProps {
  title: string;
  /**
   * `root`（默认）：大标题；`pushed`：返回按钮加单行标题。
   * `bare`：不画标题栏，子元素从状态栏下沿填到窗口底边，底部安全区与键盘自己避让；
   * `actions`、`tag`、`banner`、`selection` 不显示。自带工具栏的页面用 `PageHost.onFooter` 报告它的高度。
   */
  variant?: "root" | "pushed" | "bare";
  /** 大标题或头部卡片滚走后标题栏里的文字，缺省同 `title`；如「↓ 12.4 MB/s」这样的实时值、二级页对象的名称。 */
  compactTitle?: string;
  /** 二级页的返回按钮。放在 `PageHostContext` 里的页面不用给，由外层决定。 */
  onBack?: () => void;
  /** 右上角的按钮，最多三个，主要的放最后。 */
  actions?: readonly BarAction[];
  /** 标题下的主机标签。 */
  tag?: JSX.Element;
  /** 主机标签下的横幅。 */
  banner?: JSX.Element;
  /** 固定在标题栏下面的一行，如搜索框、`Tabs`；`scroll={false}` 的列表从它下面滚过。 */
  pinned?: JSX.Element;
  /** 内容换成另一份时给出不同的值（如 `Tabs` 选中的一项），页面直接回到顶部。 */
  contentKey?: string;
  /** 固定在底部的操作区；键盘弹出时停在键盘上方，矮窗口里正在输入时先收起，给输入框让位。 */
  footer?: JSX.Element;
  /** 内容里有原位编辑时给 true：正在输入就收起操作区，不论窗口多高、是不是外接键盘，不盖住编辑区自己的按钮。 */
  footerYields?: boolean;
  /** 多选中给出：标题栏换成标题、「全选」与「完成」，系统返回先退出多选。操作条放 `footer`。 */
  selection?: PageSelection | null;
  /** 默认 true。false 时子元素自己滚动，并用 `usePageScroll()` 接上标题栏。 */
  scroll?: boolean;
  /** 默认 true：内容有页边距与 24 的分组间距。false 时内容贴边，自己用 `PAGE_MARGIN`。 */
  padded?: boolean;
  /** 内容底部给底部栏留位；缺省由外层决定。 */
  dock?: boolean;
  /** 放在 `SplitPane` 里、外面没有导航栈；缺省由外层决定。 */
  embedded?: boolean;
  refreshing?: boolean;
  /** 给出后可以下拉刷新。 */
  onRefresh?: () => void;
  /** 默认 true。返回另有用处（如网页后退）时传 false，在 `onBackPress` 里处理；返回按钮、系统返回与边缘滑动都遵守。 */
  popOnBack?: boolean;
  /** 只在 `popOnBack` 为 false、返回被拦下时调用。 */
  onBackPress?: () => void;
  children?: JSX.Element;
}

export interface PageSelection {
  /** 如「已选 3 项」。 */
  title: string;
  onDone: () => void;
  /** 全部已选时「全选」变为「取消全选」。 */
  allSelected: boolean;
  onSelectAll: (selected: boolean) => void;
}

/** 外层（导航栈、双栏）给页面的环境。单独使用 `Page` 时没有它，只看 props。 */
export interface PageHost {
  /** 外面没有导航栈（Android 的双栏）：不包导航页，系统返回由页面自己接。 */
  embedded: boolean;
  /** 在双栏的哪一栏里；占整个窗口的宽度时为 null。 */
  column: "list" | "detail" | null;
  /** 进出都不播放系统转场。 */
  instant: () => boolean;
  /** 用户离开这一页，有没保存的内容时由外层先问；根页没有。 */
  onBack?: () => void;
  /** 有没保存的内容：系统返回与侧滑不直接退出，改为调用 `onBack`。 */
  held: () => boolean;
  /** 在双栏里由这一页接系统返回；只在显示时为 true。 */
  takesBack: () => boolean;
  /** 标题栏显示返回按钮。右栏的第一页由左栏切换，不显示。 */
  backButton: boolean;
  /** 有悬浮底部栏。 */
  dock: boolean;
  /** 这一页正在显示；隐藏的页面不接系统返回来退出多选。 */
  active: () => boolean;
  /** 停在哪里，页面视图重建后回到这里。 */
  scroll: ScrollMemory;
  /** 每加一，回到顶部。 */
  toTop: () => number;
  /** 多选开始与结束。 */
  onSelecting: (active: boolean) => void;
  /** 底部操作区的高度（含安全区），没有时为 0；提示条要让开它。 */
  onFooter: (height: number) => void;
  /** 还没保存的输入由页面保管，见 `useFieldDraft`。 */
  useDraft: UseFieldDraft;
  /** 给出内容时，用它代替页面自己的内容、横幅与底部操作：外层知道页面此刻没有东西可显示。 */
  instead?: () => JSX.Element | undefined;
}

export const PageHostContext = context<PageHost | null>(null);

/** 页边距：页面（双栏时是所在的那一栏）宽度到 600 用 24，更窄用 16。页面的最外层是这个宽度的容器。 */
export const PAGE_MARGIN = "px-4 @[600px]:px-6";

/** 行两侧的边距：`container` 用于卡片与面板；`page` 等于页边距，用于直接排在整页列表里的行。 */
export type RowMargin = "container" | "page";

/** 内容列：宽屏限制宽度并居中，标题、内容与底部操作对齐。整页宽的 `List` 给每一行加上它。 */
export const PAGE_COLUMN = "w-full max-w-180 self-center";
