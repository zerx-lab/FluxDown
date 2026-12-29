// 种子里的文件：筛选条、全选行、可展开的目录树。沿左侧勾选区上下划过可以连选，到边缘自动滚动。
import type { JSX, ListRef } from "nsh";
import { cleanup, fontScale, List, signal, View, windowSize } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, t } from "../../../i18n";
import { folderName } from "../../../shell";
import { Checkbox, EmptyState, FileIcon, hairline, Icon, IconButton, Text } from "../../../ui";
import { animateNextUpdate } from "../../../theme/motion";
import { Filters, SortMenu } from "./Filters";
import { type BtPicker, HEAD_ROW, isFolder } from "./picker";
import { NO_FILTER } from "./tree";

export interface FileListProps {
  picker: BtPicker;
  name: string;
  saveDir: string;
  /** 已提交或只读：可以浏览，不能改勾选。 */
  disabled: boolean;
  onEdit: () => void;
}

/** 左侧勾选区宽度；划选从这里开始。 */
const GUTTER = 56;
/** 离列表上下边缘这么近时自动滚动。 */
const EDGE = 56;
const SCROLL_STEP = 12;
const SCROLL_INTERVAL = 16;
const LIST_PADDING = 12;
/** 每层缩进；太深时不再缩，给名称留出位置。 */
const INDENT = 16;
const MAX_INDENT = 4;
/** 一次增减的行超过这个数就不做过渡。 */
const ANIMATED_ROWS = 60;

/** 行高固定，划选按位置换算行号。一行名称加一行大小，随系统字号变化。 */
const rowHeight = (): number => Math.round(20 + 42 * fontScale());

/** 留不出三行文件（手机横放、小屏配大字号）时，筛选条默认收起。 */
const isShort = (): boolean => windowSize().height < 140 + 430 * fontScale();

export function FileList(props: FileListProps): JSX.Element {
  const picker = props.picker;
  const many = picker.tree.files.length > 1;
  const filtersOpen = signal(!isShort());

  const toggleFilters = () => {
    const open = !filtersOpen();
    filtersOpen.set(open);
    // 看不见的条件不能继续生效。
    if (!open && picker.filtering()) picker.setFilter(NO_FILTER);
  };
  const scope = () =>
    picker.filtering()
      ? t("appBtScopeMatches", { n: picker.scopeCount() })
      : t("appBtScopeAll", { n: picker.tree.files.length, size: fmt.bytes(picker.tree.totalSize) });

  return (
    <View class="min-h-0 flex-1">
      <If when={many}>
        <If when={filtersOpen()}>
          <Filters picker={picker} />
        </If>
        <View class="flex-row items-center border-border pl-1 pr-1" style={{ borderBottomWidth: hairline() }}>
          <View class="min-w-0 flex-1 pl-2">
            <Checkbox
              checked={picker.scopeState()}
              label={scope()}
              disabled={props.disabled || picker.scopeCount() === 0}
              onChange={() => picker.toggleScope()}
              testID="bt-scope"
            />
          </View>
          <If when={isShort() || !filtersOpen()}>
            <IconButton icon="search" label={t(filtersOpen() ? "btFilterHide" : "btFilterShow")} onPress={toggleFilters} />
          </If>
          <SortMenu picker={picker} />
        </View>
      </If>
      <Rows {...props} />
    </View>
  );
}

function Rows(props: FileListProps): JSX.Element {
  const picker = props.picker;
  let list: ListRef | undefined;
  let offset = 0;
  let viewport = 0;
  let finger = 0;
  let timer: number | undefined;

  const indexAt = (y: number) => Math.floor((y + offset) / rowHeight());
  const advance = () => {
    if (picker.sweepTo(indexAt(finger))) Haptics.selection();
  };
  const stopScrolling = () => {
    clearInterval(timer);
    timer = undefined;
  };
  cleanup(stopScrolling);

  const scrollBy = () => {
    const step = finger < EDGE ? -SCROLL_STEP : finger > viewport - EDGE ? SCROLL_STEP : 0;
    const bottom = Math.max(0, picker.rows().length * rowHeight() + LIST_PADDING - viewport);
    const next = Math.max(0, Math.min(bottom, offset + step));
    if (step === 0 || next === offset) {
      stopScrolling();
      return;
    }
    offset = next;
    list?.scrollToOffset({ offset, animated: false });
    advance();
  };
  const begin = (y: number) => {
    if (props.disabled) return;
    finger = y;
    if (picker.beginSweep(indexAt(y))) Haptics.selection();
  };
  const move = (y: number) => {
    finger = y;
    advance();
    const nearEdge = y < EDGE || y > viewport - EDGE;
    if (nearEdge && picker.sweeping && timer === undefined) timer = setInterval(scrollBy, SCROLL_INTERVAL);
  };
  const finish = () => {
    stopScrolling();
    picker.endSweep();
  };
  const press = (y: number) => {
    const row = picker.rows()[indexAt(y)];
    if (row === HEAD_ROW) props.onEdit();
    else if (row !== undefined && !props.disabled) {
      Haptics.selection();
      picker.toggle(row);
    }
  };
  const fold = (row: number) => {
    const visible = picker.countOf(row);
    if (visible <= ANIMATED_ROWS) animateNextUpdate();
    picker.toggleCollapsed(row);
  };

  return (
    <View
      class="min-h-0 flex-1"
      onLayout={({ bounds }) => {
        viewport = bounds.size.height;
      }}
    >
      <List
        ref={(node: ListRef) => {
          list = node;
        }}
        class="min-h-0 flex-1"
        each={picker.rows()}
        keyExtractor={(row) => String(row)}
        estimatedItemSize={rowHeight()}
        keyboardDismissMode="on-drag"
        keyboardShouldPersistTaps="handled"
        contentStyle={{ paddingBottom: LIST_PADDING }}
        onScroll={(event) => {
          // 自动滚动时以自己算的位置为准，事件会晚到。
          if (timer === undefined) offset = event.offset.y;
        }}
        testID="bt-files"
        empty={
          <EmptyState
            icon="search"
            title={t("btFilterNoMatches")}
            actions={[{ label: t("appBtClearFilter"), onPress: () => picker.setFilter(NO_FILTER) }]}
          />
        }
      >
        {(row) => (
          <View style={{ height: rowHeight() }}>
            <If when={row() === HEAD_ROW} else={<Entry picker={picker} row={row()} disabled={props.disabled} onFold={() => fold(row())} />}>
              <Head name={props.name} saveDir={props.saveDir} onPress={() => props.onEdit()} />
            </If>
          </View>
        )}
      </List>
      <If when={picker.rows().length > 0}>
        {/* 盖在勾选框上方：列表滚动时行会换，手势要放在不动的层上。读屏与键盘用下面的勾选框。 */}
        <View
          class="absolute bottom-0 left-0 top-0"
          style={{ width: GUTTER }}
          focusable={false}
          accessibilityElementsHidden
          testID="bt-sweep"
          onPress={(event) => press(event.position.y)}
          panActivation={{ activeOffsetY: 6, failOffsetX: 12 }}
          onResponderGrant={(event) => begin(event.locationY)}
          onResponderMove={(event) => move(event.locationY)}
          onResponderRelease={finish}
          onResponderTerminate={finish}
        />
      </If>
    </View>
  );
}

/** 第一行：保存成什么、放在哪里。点开修改。 */
function Head(props: { name: string; saveDir: string; onPress: () => void }): JSX.Element {
  const place = () => (props.saveDir === "" ? t("selectSaveDir") : t("appBtSaveTo", { dir: folderName(props.saveDir) }));
  return (
    <View
      role="button"
      accessibilityLabel={t("appBtDetails")}
      accessibilityDescription={`${props.name} ${place()}`}
      onPress={() => props.onPress()}
      testID="bt-details"
      class="flex-1 flex-row items-center pr-4 transition-colors duration-120 ease-out active:bg-muted"
    >
      <View class="items-center" style={{ width: GUTTER }}>
        <Icon name="pencil" size={20} tone="muted" />
      </View>
      <View class="min-w-0 flex-1">
        <Text lines={1} ellipsis="middle" weight="medium">
          {props.name || t("btFileColumnName")}
        </Text>
        <Text variant="meta" tone="muted" lines={1} ellipsis="middle">
          {place()}
        </Text>
      </View>
      <Icon name="chevron-right" size={20} tone="muted" />
    </View>
  );
}

function Entry(props: { picker: BtPicker; row: number; disabled: boolean; onFold: () => void }): JSX.Element {
  const picker = props.picker;
  const folder = () => isFolder(props.row);
  /** 筛选时文件夹总是展开，点它等于勾选。 */
  const foldable = () => folder() && !picker.filtering();
  const detail = () => {
    const size = fmt.bytes(picker.sizeOf(props.row));
    return folder() ? t("appBtFolderDetail", { n: picker.countOf(props.row), size }) : size;
  };
  const press = () => {
    if (foldable()) {
      props.onFold();
      return;
    }
    if (props.disabled) return;
    Haptics.selection();
    picker.toggle(props.row);
  };
  return (
    <View class="flex-1 flex-row items-center">
      <View class="items-center" style={{ width: GUTTER }}>
        <Checkbox
          checked={picker.state(props.row)}
          accessibilityLabel={`${picker.name(props.row)} ${detail()}`}
          disabled={props.disabled}
          onChange={() => picker.toggle(props.row)}
          testID={`bt-check-${picker.name(props.row)}`}
        />
      </View>
      <View
        role={foldable() ? "button" : undefined}
        accessibilityLabel={foldable() ? picker.name(props.row) : undefined}
        accessibilityState={foldable() ? { expanded: !picker.isCollapsed(props.row) } : undefined}
        accessibilityElementsHidden={!foldable()}
        focusable={foldable()}
        onPress={press}
        class="min-w-0 flex-1 flex-row items-center gap-3 self-stretch pr-4 transition-colors duration-120 ease-out active:bg-muted"
        style={{ paddingLeft: Math.min(picker.depth(props.row), MAX_INDENT) * INDENT }}
      >
        <If when={folder()} else={<FileIcon name={picker.name(props.row)} size={24} />}>
          <Icon name="folder" size={24} tone="muted" />
        </If>
        <View class="min-w-0 flex-1">
          <Text lines={1} ellipsis="middle" weight={folder() ? "medium" : undefined}>
            {picker.name(props.row)}
          </Text>
          <Text variant="meta" tone="muted" lines={1} numeric>
            {detail()}
          </Text>
        </View>
        <If when={foldable()}>
          <View class={`transition-transform duration-200 ease-out motion-reduce:transition-none ${picker.isCollapsed(props.row) ? "" : "rotate-90"}`}>
            <Icon name="chevron-right" size={20} tone="muted" />
          </View>
        </If>
      </View>
    </View>
  );
}
