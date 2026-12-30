// 组件库的唯一入口：页面只从这里导入，不直接引用单个文件，也不用 `nsh/base` 的裸组件。

// 基础
export { Slider, type SliderProps, Stepper, type StepperProps } from "./adjust";
export {
  Button,
  type ButtonProps,
  type ButtonVariant,
  FloatingActions,
  IconButton,
  IconButtonGroup,
  type IconButtonProps,
  RoundButton,
  type RoundButtonProps,
} from "./Button";
export { Chip, type ChipProps } from "./Chip";
export { FileIcon, type FileIconProps, FileTile, type FileTileProps, type TileBadge } from "./FileIcon";
export { setFileIconPack } from "./filePacks";
export { Icon, type IconProps, type IconSize } from "./Icon";
export type { IconName } from "./icons.gen";
export {
  Badge,
  type BadgeProps,
  type BadgeTone,
  Divider,
  type DividerProps,
  hairline,
  Skeleton,
  type SkeletonProps,
  Spinner,
  type SpinnerProps,
  StatusDot,
  type StatusDotProps,
} from "./marks";
export { OptionGrid, OptionTile, type OptionTileProps } from "./OptionTile";
export { Segmented, type SegmentedOption, type SegmentedProps } from "./Segmented";
export { type Stat, Stats } from "./Stats";
export { Tabs } from "./Tabs";
export { StatusLine, type StatusLineProps, Text, type TextProps, type TextTone, type TextVariant } from "./Text";
export { Checkbox, type CheckboxProps, Switch, type SwitchProps } from "./toggles";

// 输入
export { CommitNumber, type CommitNumberProps, type CommitNumberRef, CommitText, type CommitTextDraft, type CommitTextProps } from "./CommitField";
export type { FieldDraft, UseFieldDraft } from "./draft";
export { Field, type FieldKind, type FieldProps, SearchField, type SearchFieldProps, TextArea, type TextAreaProps } from "./Field";
export { type FieldNote, useFieldNote } from "./FieldFrame";
export { FooterNote, type FooterNoteProps } from "./FooterNote";
export { revealTyping } from "./revealTyping";
export { NumberField, type NumberFieldProps, type NumberUnit } from "./NumberField";
export { OtpField, type OtpFieldProps } from "./OtpField";
export { TimeRow, type TimeRowProps } from "./TimeRow";

// 容器
export {
  Banner,
  type BannerProps,
  type BannerTone,
  Card,
  type CardProps,
  Disclosure,
  type DisclosureProps,
  EmptyState,
  type EmptyStateProps,
  Section,
  type SectionProps,
} from "./containers";
export { HostPill, type HostPillProps } from "./HostPill";
export { Toolbar, type ToolbarProps } from "./Toolbar";
export { Page } from "./Page";
export {
  PAGE_COLUMN,
  PAGE_MARGIN,
  type PageHost,
  PageHostContext,
  type PageProps,
  type PageSelection,
} from "./pageHost";
export {
  createScrollMemory,
  type PageListProps,
  type PageScroll,
  type PageScrollOptions,
  resetScroll,
  type ScrollMemory,
  usePageScroll,
} from "./pageScroll";
export type { RowMargin } from "./pageHost";
export { Row, type RowAction, type RowProps, type RowToggle } from "./Row";

// 浮层
export { type ConfirmAction, ConfirmPanel, type ConfirmPanelProps } from "./ConfirmPanel";
export { glassFloating } from "./glass";
export { readableGlass } from "./ios/controlsButton";
export { ActionMenu, type ActionMenuProps, ContextMenu, type ContextMenuProps } from "./menus";
export { type SelectOption, SelectSheet, type SelectSheetProps } from "./SelectSheet";
export { isSheetOpen, Sheet, type SheetCloseReason, type SheetProps } from "./Sheet";
export { Toast, type ToastContent, type ToastProps } from "./Toast";

// 传输
export { Arrival, type ArrivalProps } from "./Arrival";
export { type FlowSegment, type FlowState, FlowTrack, type FlowTrackProps } from "./FlowTrack";
export { ProgressLine, type ProgressLineProps } from "./progress";
export { SegmentMap, type SegmentMapProps } from "./SegmentMap";
export {
  MetricNumber,
  type MetricNumberProps,
  type ScrubPoint,
  SpeedSparkline,
  type SpeedSparklineProps,
  SpeedStrip,
  type SpeedStripProps,
} from "./speed";

// 列表
export { ReorderList, type ReorderListProps } from "./ReorderList";
export { SectionHeader, type SectionHeaderProps } from "./SectionHeader";
export { SelectableRow, type SelectableRowProps } from "./SelectableRow";
export { closeSwipeRows, type SwipeAction, SwipeRow, type SwipeRowProps } from "./SwipeRow";

// 导航
export { Dock, SideRail } from "./nav";
export type { DockProps, NavItem, NavProgress, SideRailProps } from "./navItem";
export { SplitPane, type SplitPaneProps } from "./SplitPane";

// 共用
export { dockInset, hasRail, isCramped, isLandscape, isLargeText, isShort, isWide, keyboardHeight } from "./env";
export { setSystemControls } from "./ios/controls";
export { SheetAsks } from "./SheetAsks";
export { setUiStrings, type UiStrings } from "./strings";
export { formatTime } from "./time";
export type { ActionEntry, ActionItem, BarAction, ButtonAction, StatusTone } from "./types";
