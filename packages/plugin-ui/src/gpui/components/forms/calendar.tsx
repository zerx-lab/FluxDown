// `Calendar` / `DatePicker` / `TimeField`：网格、浮层与键盘归 `nsh/base`，月份与星期按宿主 locale 写。
import { cleanup, effect, Text, untracked, View, type ViewStyle } from "nsh";
import { Calendar as BaseCalendar, type CalendarEntry, DatePicker as BaseDatePicker, TimeField as BaseTimeField } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { fluxdown } from "../../fluxdown";
import { Kids } from "../../render/draw";
import { ownerOf, releasePress, swallowPress, type Touch } from "../../render/events";
import { pointerPress, PressLayer } from "../../render/press";
import { colors } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { type CalendarDate, CalendarState, DatePickerState, type Month, TimeFieldState } from "./calendar_state";
import { boolean, clickThrough, flag, focusRing, integer, prop, refuse, stateOf, string, textProp, word } from "./common";
import { Glyph } from "./glyph";

/** 按宿主 locale 写日期字段；时间部分固定 UTC，避免时区挪日。 */
function format(year: number, month: number, day: number, options: Intl.DateTimeFormatOptions): string {
  return new Intl.DateTimeFormat(fluxdown.locale(), { ...options, timeZone: "UTC" }).format(Date.UTC(year, month - 1, day));
}

// 今天用浅底（不描边）；选中的实底压过今天。
const ITEM =
  "items-center justify-center rounded-md hover:bg-muted data-today:bg-muted data-range-middle:bg-muted " +
  "selected:bg-primary data-range-start:bg-primary data-range-end:bg-primary disabled:opacity-50 focus:border focus:border-ring";

/** 星期表头：中日韩用单字，其余取两个字母（同 gpui-component 的 `Calendar.week`）。 */
function weekday(day: number): string {
  // 1978-01-01 是周日。
  if (/^(zh|ja|ko)/.test(fluxdown.locale())) return format(1978, 1, 1 + day, { weekday: "narrow" });
  return format(1978, 1, 1 + day, { weekday: "short" }).slice(0, 2);
}

/** `months` 大于 1 时每个月的标题带年份；`selected` 判断某天是否选中（决定文字颜色）。 */
function item(entry: CalendarEntry, months: number, selected: (date: string) => boolean) {
  const month = () => format(entry.year, entry.value, 1, { month: "long" });
  // 多月时标题两行,行高同 gpui 默认(1.618 × 字号)。
  const title = () => ({ fontSize: 14, lineHeight: 23, fontWeight: 500, paddingHorizontal: 8, color: colors().foreground, textAlign: "center" as const });
  switch (entry.kind) {
    case "previous":
      return <Glyph name="chevronLeft" color={colors().foreground} />;
    case "next":
      return <Glyph name="chevronRight" color={colors().foreground} />;
    case "monthToggle":
      return <Text style={title()}>{months > 1 ? `${month()}\n${entry.year}` : month()}</Text>;
    case "yearToggle":
      return <Text style={title()}>{String(entry.value)}</Text>;
    case "month":
      return <Text style={{ fontSize: 12, color: colors().foreground }}>{month()}</Text>;
    case "weekday":
      // gpui-base 把星期标成 muted + disabled,gpui-component 因此再压一半透明度。
      return <Text style={{ fontSize: 12, color: colors().muted_foreground, opacity: 0.5 }}>{weekday(entry.value)}</Text>;
    default:
      return (
        <Text
          style={{
            fontSize: 14,
            color:
              entry.date && selected(entry.date)
                ? colors().primary_foreground
                : entry.outside
                  ? colors().muted_foreground
                  : colors().foreground,
          }}
        >
          {String(entry.value)}
        </Text>
      );
  }
}

/** `Calendar` 与日期浮层里的日历共用的部件样式（尺寸同 gpui-component：32px 格、行间无缝）。 */
const parts = (months: number, selected: (date: string) => boolean) => ({
  headerClass: "flex-row items-center justify-between gap-1",
  // 多月并排时周数不同,各月垂直居中、水平均分留白。
  bodyClass: "flex-row items-center justify-around",
  monthClass: "gap-0",
  rowClass: "flex-row",
  itemClass: ITEM,
  itemStyle: { minWidth: 32, minHeight: 32 },
  previousAccessibilityLabel: word("previous"),
  nextAccessibilityLabel: word("next"),
  renderItem: (entry: CalendarEntry) => item(entry, months, selected),
});

const monthDate = ({ year, month }: Month) => `${year}-${String(month).padStart(2, "0")}-01`;

/**
 * 翻月只体现在画出的月份标题上(`nsh/base` 的 Calendar 不上报):挂着的标题里最早的一个就是
 * 当前视图月份,写回状态,`month()` 读得到、重新挂载停在原处(gpui 把它存在 `CalendarState` 里)。
 */
function monthTracker(state: () => Pick<CalendarState, "shown">) {
  // 每个标题一条记录：`nsh/base` 按位置复用标题项，翻页时月份会短暂重复。
  const mounted = new Set<{ at: number }>();
  // 翻页时新旧标题先后到达,整体卸载时逐个离开:等这一轮结束再看。
  const sync = () =>
    queueMicrotask(() => {
      if (!mounted.size) return;
      const first = Math.min(...Array.from(mounted, (title) => title.at));
      const year = Math.floor(first / 12);
      const month = (first % 12) + 1;
      const shown = untracked(state().shown);
      if (shown.year !== year || shown.month !== month) state().shown.set({ year, month });
    });
  return (entry: CalendarEntry) => {
    if (entry.kind !== "monthToggle") return;
    effect(() => {
      const title = { at: entry.year * 12 + entry.value - 1 };
      mounted.add(title);
      sync();
      cleanup(() => {
        mounted.delete(title);
        sync();
      });
    });
  };
}

function CalendarView(props: DrawProps) {
  const state = () => props.node().props.state as CalendarState;
  const track = monthTracker(state);
  const start = untracked(() => state().shown());
  // 原生格子的点击不截断，祖先的 `on_click` 照常；按下本来就由触摸事件冒泡。抬起先于 NSH 的
  // `onChange` 到达，补给祖先的点击延后一拍，保持"日历先、祖先后"。
  const silent = pointerPress(props.node, () => true);
  const press = { ...silent, up: (e: Touch) => void setTimeout(() => silent.up(e), 0) };
  const picked = ({ value }: { value: CalendarDate }) => {
    const current = state();
    current.owner = ownerOf(props.node());
    current.pick(value);
  };
  const months = () => (props.node().props.number_of_months as number | undefined) ?? 1;
  const selected = (date: string) => {
    const value = state().value();
    return Array.isArray(value) ? value.includes(date) : value === date;
  };
  return (
    <BaseCalendar
      {...props.frame.events}
      {...parts(months(), selected)}
      renderItem={(entry: CalendarEntry) => {
        track(entry);
        return (
          <>
            {item(entry, months(), selected)}
            {/* 星期表头不可按，点击由 NSH 直接交给祖先。 */}
            <If when={entry.kind !== "weekday"}>
              <PressLayer node={props.node} press={press} />
            </If>
          </>
        );
      }}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      value={state().value()}
      range={Array.isArray(state().value())}
      // 有选中值时 `nsh/base` 以值所在月份为准。
      defaultMonth={monthDate(start)}
      numberOfMonths={months()}
      onChange={picked}
      onChangeStart={({ value }) => state().start(value)}
      style={{
        flexDirection: "column",
        flexShrink: 0,
        width: 248 * months(),
        rowGap: 2,
        padding: 12,
        borderWidth: 1,
        borderColor: colors().border,
        borderRadius: uiTheme().radius.lg,
        backgroundColor: colors().background,
        ...props.frame.style,
      }}
    />
  );
}

function DatePickerView(props: DrawProps) {
  const state = () => props.node().props.state as DatePickerState;
  const disabled = () => flag(props.node(), "disabled");
  const track = monthTracker(state);
  // 触发器的点击原生不截断。禁用时 NSH 把点按直接交给祖先，不必补。
  const press = pointerPress(props.node, () => true);
  const picker = parts(1, (date) => state().picked() === date);
  const shown = () => {
    const value = state().picked();
    return value
      ? format(Number(value.slice(0, 4)), Number(value.slice(5, 7)), Number(value.slice(8)), { year: "numeric", month: "2-digit", day: "2-digit" })
      : undefined;
  };
  const placeholder = () => textProp(props.node(), "placeholder") ?? word("pickDate");
  return (
    <BaseDatePicker
      {...props.frame.events}
      {...picker}
      renderItem={(entry: CalendarEntry) => {
        track(entry);
        return picker.renderItem(entry);
      }}
      testID={props.frame.testID}
      value={state().picked()}
      // 有选中值时 `nsh/base` 回到值所在月份。
      defaultMonth={monthDate(state().shown())}
      disabled={disabled()}
      accessibilityLabel={placeholder()}
      presentation="popover"
      // 原生在选择器上按 Delete / Backspace 清空，与 `cleanable` 无关；NSH 只有 `cleanable` 时认这两个键，
      // 清除按钮不画。
      cleanable
      clearButtonStyle={{ display: "none" }}
      onChange={({ value }) => state().pick(typeof value === "string" ? value : null)}
      style={{ width: "100%", flexShrink: 0, ...props.frame.style }}
      popupStyle={{
        padding: 12,
        rowGap: 2,
        borderWidth: 1,
        borderColor: colors().border,
        borderRadius: uiTheme().radius.lg,
        backgroundColor: colors().background,
        boxShadow: "0 8px 24px #00000033",
      }}
      trigger={
        <View
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            alignSelf: "stretch",
            width: "100%",
            columnGap: 4,
            height: 32,
            minWidth: 0,
            paddingLeft: 10,
            paddingRight: 10,
            borderWidth: 1,
            borderColor: colors().input,
            borderRadius: uiTheme().radius.md,
            backgroundColor: colors().background,
            opacity: disabled() ? 0.5 : 1,
          }}
        >
          <Text style={{ fontSize: 14, flexShrink: 1, numberOfLines: 1, color: shown() ? colors().foreground : colors().muted_foreground }}>
            {shown() ?? placeholder()}
          </Text>
          <If when={!disabled()}>
            <Glyph name="calendar" size={12} color={colors().muted_foreground} />
            <PressLayer node={props.node} press={press} />
          </If>
        </View>
      }
    />
  );
}

function TimeFieldView(props: DrawProps) {
  const state = () => props.node().props.state as TimeFieldState;
  const disabled = () => flag(props.node(), "disabled");
  // 原生段上的按下 `stop_propagation`，段外的照常冒泡。
  let onSegment = false;
  return (
    <BaseTimeField
      {...props.frame.events}
      onMouseUp={(e: Parameters<typeof clickThrough>[1]) => {
        if (!onSegment) clickThrough(props.node(), e);
        onSegment = false;
      }}
      renderSegment={(segment) => (
        <>
          <Text style={{ fontSize: 14, color: colors().foreground }}>{segment.label}</Text>
          <If when={!disabled()}>
            <View
              focusable={false}
              style={{ position: "absolute", top: 0, left: 0, right: 0, bottom: 0 }}
              onTouchStart={(e: Touch) => {
                onSegment = true;
                swallowPress(props.node(), e);
              }}
              onTouchEnd={releasePress}
              onTouchCancel={() => {
                onSegment = false;
                releasePress();
              }}
            />
          </If>
        </>
      )}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      value={state().picked()}
      precision="minute"
      hourCycle="h23"
      disabled={disabled()}
      accessibilityLabel={word("time")}
      onChange={({ value }) => state().picked.set(value)}
      segmentClass="rounded-sm px-0.5 focus:bg-accent"
      segmentStyle={{ fontSize: 14, color: colors().foreground }}
      separatorStyle={{ fontSize: 14, color: colors().foreground }}
      style={{
        flexDirection: "row",
        alignItems: "center",
        flexShrink: 0,
        height: 32,
        paddingLeft: 4,
        paddingRight: 4,
        borderWidth: 1,
        borderColor: colors().input,
        borderRadius: uiTheme().radius.md,
        backgroundColor: colors().background,
        opacity: disabled() ? 0.5 : 1,
        ...props.frame.style,
      }}
      focusStyle={{ borderColor: colors().ring, boxShadow: `0 0 0 2px ${withAlpha(colors().ring, 0.25)}` }}
    />
  );
}

/** gpui-base 的 DatePicker 只是带焦点的外壳：触发器与日历都由脚本画；它没有按键上下文，回车与 Esc 收不到。 */
function HeadlessDatePicker(props: DrawProps) {
  return (
    <View
      {...props.frame.events}
      role="combobox"
      focusable={!flag(props.node(), "disabled")}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      accessibilityState={{ expanded: flag(props.node(), "open"), disabled: flag(props.node(), "disabled") }}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
      focusVisibleStyle={focusRing()}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

const calendar = component("component.Calendar", {
  draw: CalendarView,
  methods: { number_of_months: prop("number_of_months", "Calendar.number_of_months", integer), ...refuse("disabled", "selected", "on_click") },
});
const picker = component("component.DatePicker", {
  draw: DatePickerView,
  methods: {
    placeholder: prop("placeholder", "DatePicker.placeholder", string),
    disabled: prop("disabled", "DatePicker.disabled", boolean),
    ...refuse("selected", "on_click"),
  },
});
const timeField = component("component.TimeField", {
  draw: TimeFieldView,
  methods: { disabled: prop("disabled", "TimeField.disabled", boolean), ...refuse("selected", "on_click") },
});
const headlessPicker = component("base.DatePicker", { draw: HeadlessDatePicker });

function withState<T>(make: typeof calendar, value: unknown, kind: abstract new (...args: never[]) => T, api: string) {
  const element = make();
  element.node.props.state = stateOf(value, kind, api);
  return element;
}

provide("gpui-component", {
  CalendarState: { new: () => new CalendarState() },
  Calendar: { new: (state: unknown) => withState(calendar, state, CalendarState, "Calendar.new(state)") },
  DatePickerState: { new: () => new DatePickerState() },
  DatePicker: { new: (state: unknown) => withState(picker, state, DatePickerState, "DatePicker.new(state)") },
  TimeFieldState: { new: () => new TimeFieldState() },
  TimeField: { new: (state: unknown) => withState(timeField, state, TimeFieldState, "TimeField.new(state)") },
});
provide("gpui-base", {
  CalendarState: { new: () => new CalendarState() },
  DatePicker: {
    new: (id: unknown, focus: unknown) => {
      if (typeof id !== "string" && typeof id !== "number") throw new TypeError("DatePicker.new(id, focus_handle) needs an id");
      const element = headlessPicker(String(id));
      // `track_focus` 顺带校验它是 FocusHandle。
      return element.track_focus(focus);
    },
  },
});
