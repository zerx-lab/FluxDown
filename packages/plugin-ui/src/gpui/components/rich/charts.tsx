// `BarChart` / `LineChart` / `AreaChart` / `PieChart` / `RadarChart`，画在 `nsh/base/plot` 上。
import { computed, signal, type Signal, Text, View, type ViewStyle } from "nsh";
import { Area, Bar, Grid, Line, Pie, Plot, PlotAxis, RadialGrid, RadialLine } from "nsh/base/plot";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { callContext } from "../../context";
import { type Element, inLayout, type Node } from "../../element";
import { ownerOf } from "../../render/events";
import { textStyle } from "../../render/text";
import { report } from "../../scope";
import { colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { boolean, mode, noChildren, prop, refuse, whole } from "./common";

type Kind = "BarChart" | "LineChart" | "AreaChart" | "PieChart" | "RadarChart";
interface Row {
  label: string;
  value: number;
}

/** 一次物化取一份行数据快照；形状不对时整张图换成错误文字。 */
function snapshot(node: Node): Row[] {
  const rows = node.props.rows as (cx: unknown) => unknown;
  const data = inLayout(node, () => rows(callContext(ownerOf(node))));
  if (!Array.isArray(data)) throw new TypeError("a chart row callback must return an array");
  return data.map((row: Partial<Row> | null, i) => {
    if (typeof row !== "object" || row === null) throw new TypeError(`chart row ${i} must be a plain object`);
    if (typeof row.label !== "string") throw new TypeError(`chart row ${i} must have string field \`label\``);
    if (typeof row.value !== "number" || !Number.isFinite(row.value)) throw new TypeError(`chart row ${i} must have finite number field \`value\``);
    return { label: row.label, value: row.value };
  });
}

// 版面数值照 gpui-component:10px 文字、数值轴左侧 32、类目轴下方 18、柱顶数值 12、折线顶部留白 10。
const AXIS_TEXT = () => ({ color: colors().muted_foreground, fontSize: 10, lineHeight: 12 });
const GRID_STYLE = () => ({ stroke: withAlpha(colors().border, 0.6), strokeWidth: 1, strokeDasharray: "4 2" });
const AXIS_LINE = () => ({ height: 1, backgroundColor: colors().border });
const VALUE_AXIS_GAP = 32;
const AXIS_GAP = 18;
const LABEL_HEIGHT = 12;
const LINE_TOP = 10;
/** gpui 默认主题的 `chart_1` / `chart_2`;图表色与主色无关。 */
const CHART_1 = "#93c5fd";
const CHART_2 = "#3b82f6";

/**
 * gpui `ScaleBand` 的柱位:柱宽封顶时柱从格子起点画而不居中,右侧留白与左侧不等。
 * 换算成 NSH(d3)的内外边距,多出的留白从绘图区右侧扣掉。
 */
function bandLayout(width: number, count: number) {
  if (count < 2 || width <= 0) return { paddingInner: 0.4, paddingOuter: 0.2, excess: 0 };
  const average = width / count;
  const outer = average * 0.2;
  const step = ((width - outer * 2) / count) * (1 + 0.4 / (count - 1));
  const band = Math.min(average * 0.6, 30);
  return { paddingInner: 1 - band / step, paddingOuter: outer / step, excess: width - (outer * 2 + step * (count - 1) + band) };
}

/** 含 0 的数据范围。 */
function extent(rows: readonly Row[]): [number, number] {
  let low = 0;
  let high = 0;
  for (const { value } of rows) {
    low = Math.min(low, value);
    high = Math.max(high, value);
  }
  return low === high ? [0, 1] : [low, high];
}

/** 把范围外扩到 `count` 个刻度落在 1、2、2.5、5 的整数倍上(gpui `nice_extent`)。 */
function niceExtent([low, high]: [number, number], count: number): [number, number] {
  const steps = count - 1;
  const raw = (high - low) / steps;
  const power = 10 ** Math.floor(Math.log10(raw));
  for (const m of [1, 2, 2.5, 5, 10]) {
    const step = m * power;
    const lo = Math.floor(low / step) * step;
    const hi = Math.ceil(high / step) * step;
    const used = (hi - lo) / step;
    if (used > steps + 1e-3) continue;
    const spare = (steps - Math.round(used)) * step;
    return lo < 0 && hi <= 0 ? [lo - spare, hi] : [lo, hi + spare];
  }
  return [low, high];
}

/** 从上到下四等分的值;含下端时五个。 */
const quarters = ([low, high]: [number, number], count: number) => Array.from({ length: count }, (_, i) => high - ((high - low) * i) / 4);

const tickText = (value: number) => (Math.abs(value - Math.round(value)) < 0.001 ? String(Math.round(value)) : value.toFixed(1));

interface ViewProps {
  props: DrawProps;
  rows: () => Row[];
  hovered: Signal<number | null>;
  size: () => { width: number; height: number } | undefined;
}

/** 所有图共用的悬停提示与读屏文字。 */
function hover(view: ViewProps) {
  const row = () => {
    const i = view.hovered();
    return i === null ? undefined : view.rows()[i];
  };
  return {
    onHoverChange: ({ index }: { index: number | null }) => view.hovered.set(index),
    tooltipContent: (
      <If when={row()}>
        <View
          style={{
            paddingLeft: 8,
            paddingRight: 8,
            paddingTop: 4,
            paddingBottom: 4,
            rowGap: 2,
            borderRadius: uiTheme().radius.md,
            borderWidth: 1,
            borderColor: colors().border,
            backgroundColor: colors().surface,
            boxShadow: "0 4px 12px #0000001f",
          }}
        >
          <Text style={{ fontSize: 12, lineHeight: 16, color: colors().surface_foreground, fontWeight: "600" }}>{row()?.label}</Text>
          <Text style={{ fontSize: 12, lineHeight: 16, color: colors().muted_foreground }}>{String(row()?.value)}</Text>
        </View>
      </If>
    ),
    accessibilityLabel: view.rows()
      .map((r) => `${r.label}: ${r.value}`)
      .join(", "),
  };
}

function Cartesian(view: ViewProps & { kind: "BarChart" | "LineChart" | "AreaChart" }) {
  const node = () => view.props.node();
  const on = (name: string, fallback: boolean) => (node().props[name] as boolean | undefined) ?? fallback;
  const bar = view.kind === "BarChart";
  const axis = () => on(bar ? "label_axis" : "x_axis", true);
  const valueAxis = () => bar && on("value_axis", false);
  /** 柱图取整刻度;折线 / 面积图从 0 到最大值,顶部留 10。 */
  const range = computed((): [number, number] => {
    if (bar) return niceExtent(extent(view.rows()), 5);
    const [low, high] = extent(view.rows());
    const height = (view.size()?.height ?? 0) - (axis() ? AXIS_GAP : 0);
    return [low, height > LINE_TOP ? low + ((high - low) * height) / (height - LINE_TOP) : high];
  });
  const ticks = computed(() => {
    const margin = (node().props.tick_margin as number | undefined) ?? 1;
    return view.rows().flatMap((_, i) => (i % margin === 0 ? [i] : []));
  });
  const curve = () => (node().props.curve as "natural" | "linear" | "stepAfter" | undefined) ?? "natural";
  const shared = computed(() => hover(view));
  const gap = () => (valueAxis() ? VALUE_AXIS_GAP : 0);
  const top = bar ? LABEL_HEIGHT : 0;
  const bottom = () => (axis() ? AXIS_GAP : 0);
  const yScale = computed(() => ({ type: "linear" as const, domain: range() }));
  const band = computed(() => bandLayout((view.size()?.width ?? 0) - gap(), view.rows().length));
  /** 值轴标签的顶边:自己摆放,原生纵轴会在上下各缩进半行。 */
  const labelTop = (value: number) => {
    const [low, high] = range();
    const height = (view.size()?.height ?? 0) - top - bottom();
    return top + (height * (high - value)) / (high - low) - 6;
  };
  return (
    <View
      style={{
        flexGrow: 1,
        alignSelf: "stretch",
        flexDirection: "column",
        position: "relative",
        paddingLeft: gap(),
        paddingTop: top,
        paddingBottom: bottom(),
      }}
    >
      <View style={{ flexGrow: 1, alignSelf: "stretch", position: "relative" }}>
        {/* 网格与轴线铺满整宽,柱图的绘图区右侧比它们窄。 */}
        <If when={on("grid", true)}>
          <Plot data={view.rows()} y="value" yScale={yScale()} style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}>
            <Grid y={quarters(range(), 4)} style={GRID_STYLE()} />
          </Plot>
        </If>
        <If when={axis()}>
          <View style={{ position: "absolute", left: 0, right: 0, bottom: 0, ...AXIS_LINE() }} />
        </If>
        <Plot
          data={view.rows()}
          y="value"
          xScale={bar ? { type: "band", paddingInner: band().paddingInner, paddingOuter: band().paddingOuter, maxBandWidth: 30 } : { type: "point" }}
          yScale={yScale()}
          crossLineClass={bar ? undefined : "w-px"}
          crossLineStyle={bar ? undefined : { backgroundColor: colors().border }}
          dotStyle={{ width: 8, height: 8, borderRadius: 4, backgroundColor: CHART_2, borderWidth: 1, borderColor: colors().background }}
          {...shared()}
          style={{ position: "absolute", top: 0, right: bar ? band().excess : 0, bottom: 0, left: 0 }}
        >
          <If when={view.kind === "LineChart"}>
            <Line y="value" curve={curve()} dot={node().props.dot === true} dotStyle={{ width: 8, height: 8, borderRadius: 4, backgroundColor: CHART_2 }} style={{ stroke: CHART_2, strokeWidth: 2 }} />
          </If>
          <If when={bar}>
            <Bar
              value="value"
              inactiveOpacity={0.5}
              label={(d: Row) => String(d.value)}
              labelStyle={{ color: colors().foreground, fontSize: 10, lineHeight: 12 }}
              style={{ fill: CHART_2 }}
            />
          </If>
          <If when={view.kind === "AreaChart"}>
            <Area curve={curve()} style={{ fill: withAlpha(CHART_2, 0.4), stroke: CHART_2, strokeWidth: 1 }} />
          </If>
          <If when={axis()}>
            <PlotAxis
              placement="bottom"
              tickValues={ticks()}
              format={(value) => view.rows()[Math.round(value)]?.label ?? null}
              labelStyle={{ ...AXIS_TEXT(), paddingTop: bar ? 2 : 6 }}
            />
          </If>
        </Plot>
      </View>
      <If when={valueAxis()}>
        <Each of={quarters(range(), 5)} key={(_: number, i: number) => i}>
          {(value: () => number) => (
            <Text style={{ ...AXIS_TEXT(), position: "absolute", left: 0, top: labelTop(value()), width: VALUE_AXIS_GAP - 4, textAlign: "right", numberOfLines: 1 }}>
              {tickText(value())}
            </Text>
          )}
        </Each>
      </If>
    </View>
  );
}

function PieView(view: ViewProps) {
  const node = () => view.props.node();
  const shared = computed(() => hover(view));
  const labels = () => node().props.labels === true;
  return (
    <Plot data={view.rows()} {...shared()} tooltipPlacement="pointer" tooltipOffset={8} style={{ flexGrow: 1, alignSelf: "stretch" }}>
      <Pie
        value="value"
        innerRadius={(node().props.inner_radius as number | undefined) ?? 0}
        outerRadius={(view.size()?.height ?? 0) * 0.4}
        padAngle={(node().props.pad_angle as number | undefined) ?? 0}
        hoverLift={4}
        hoverDim={0.4}
        label={labels() ? (d: Row) => d.label : null}
        labelGap={15}
        labelStyle={{ color: colors().foreground, fontSize: 10, lineHeight: 12 }}
        labelLineStyle={{ stroke: colors().border, strokeWidth: 1 }}
        style={{ fill: CHART_2 }}
      />
    </Plot>
  );
}

function RadarView(view: ViewProps) {
  const node = () => view.props.node();
  const shared = computed(() => hover(view));
  const top = computed(() => extent(view.rows())[1]);
  const radius = () => (view.size()?.height ?? 0) * 0.4;
  const rings = computed(() => {
    const levels = (node().props.grid_levels as number | undefined) ?? 4;
    return Array.from({ length: levels }, (_, i) => (top() * (i + 1)) / levels);
  });
  return (
    <View style={{ flexGrow: 1, alignSelf: "stretch" }}>
      <Plot
        data={view.rows()}
        y="value"
        yScale={{ type: "linear", domain: [0, top()] }}
        {...shared()}
        tooltipPlacement="pointer"
        tooltipOffset={8}
        dotStyle={{ width: 8, height: 8, borderRadius: 4, backgroundColor: CHART_1 }}
        style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0 }}
      >
        <If when={node().props.grid !== false}>
          <RadialGrid rings={rings()} spokes outerRadius={radius()} style={{ stroke: withAlpha(colors().border, 0.6), strokeWidth: 1 }} />
        </If>
        <RadialLine
          radius="value"
          closed
          dot={node().props.dot === true}
          dotStyle={{ width: 8, height: 8, borderRadius: 4, backgroundColor: CHART_1 }}
          outerRadius={radius()}
          style={{ stroke: CHART_1, strokeWidth: 2, fill: withAlpha(CHART_1, 0.3) }}
        />
      </Plot>
      {/* 维度名称沿外圈摆放；不接指针，让悬停落在图上。 */}
      <If when={radius() > 0}>
        <Each of={view.rows()} key={(_: Row, i: number) => i}>
          {(row: () => Row, index: () => number) => {
            const angle = () => (index() / view.rows().length) * Math.PI * 2;
            const sin = () => Math.sin(angle());
            const cos = () => Math.cos(angle());
            const left = () => view.size()!.width / 2 + (radius() + 10) * sin() - 40 * (1 - Math.round(sin()));
            const y = () => view.size()!.height / 2 - (radius() + 10) * cos() - 6 * (1 + Math.round(cos()));
            return (
              <View style={{ position: "absolute", pointerEvents: "none", left: left(), top: y(), width: 80 }}>
                <Text style={{ ...AXIS_TEXT(), numberOfLines: 1, textAlign: Math.round(sin()) === 0 ? "center" : sin() > 0 ? "left" : "right" }}>
                  {row().label}
                </Text>
              </View>
            );
          }}
        </Each>
      </If>
    </View>
  );
}

function ChartView(props: DrawProps & { kind: Kind }) {
  const hovered = signal<number | null>(null);
  const size = signal<{ width: number; height: number } | undefined>(undefined);
  const data = computed((): { rows: Row[]; error?: string } => {
    try {
      return { rows: snapshot(props.node()) };
    } catch (error) {
      report(`${props.kind} data`, error);
      return { rows: [], error: `Failed to build ${props.kind} data: ${error instanceof Error ? error.message : String(error)}` };
    }
  });
  const view: ViewProps = { props, rows: () => data().rows, hovered, size };
  return (
    <View
      testID={props.frame.testID}
      onLayout={({ bounds }) => size.set(bounds.size)}
      style={{ flexDirection: "column", width: "100%", height: "100%", flexShrink: 1, minWidth: 0, ...props.frame.style }}
    >
      <If
        when={data().error}
        else={
          <>
            <If when={props.kind === "PieChart"}>
              <PieView {...view} />
            </If>
            <If when={props.kind === "RadarChart"}>
              <RadarView {...view} />
            </If>
            <If when={props.kind !== "PieChart" && props.kind !== "RadarChart"}>
              <Cartesian {...view} kind={props.kind as "BarChart"} />
            </If>
          </>
        }
      >
        {(message) => <Text style={textStyle({ ...props.ink(), color: colors().destructive, fontSize: 12, lineHeight: 16 }) as ViewStyle}>{message()}</Text>}
      </If>
    </View>
  );
}

const flag = (name: string, owner: string): Method => prop(name, (v) => boolean(v, `${owner}.${name}`));
const count = (name: string): Method => prop(name, (v) => whole(v, 1, `${name} expects a positive integer`));
const amount = (name: string): Method =>
  prop(name, (v) => {
    if (typeof v !== "number" || !Number.isFinite(v) || v < 0) throw new TypeError(`${name} expects a non-negative finite number`);
    return v;
  });
const curves = { natural: mode("curve", "natural"), linear: mode("curve", "linear"), step_after: mode("curve", "stepAfter") };

const methods: Record<Kind, Record<string, Method>> = {
  BarChart: { grid: flag("grid", "Chart"), label_axis: flag("label_axis", "Chart"), value_axis: flag("value_axis", "Chart"), tick_margin: count("tick_margin") },
  LineChart: { grid: flag("grid", "Chart"), x_axis: flag("x_axis", "Chart"), tick_margin: count("tick_margin"), dot: mode("dot", true), ...curves },
  AreaChart: { grid: flag("grid", "Chart"), x_axis: flag("x_axis", "Chart"), tick_margin: count("tick_margin"), ...curves },
  PieChart: { inner_radius: amount("inner_radius"), pad_angle: amount("pad_angle"), labels: flag("labels", "Chart") },
  RadarChart: { grid: flag("grid", "Chart"), grid_levels: count("grid_levels"), dot: mode("dot", true) },
};

const constructors = Object.fromEntries(
  (Object.keys(methods) as Kind[]).map((kind) => {
    const make = component(`component.${kind}`, {
      draw: (props) => <ChartView {...props} kind={kind} />,
      methods: {
        ...refuse(kind),
        child: noChildren("charts do not accept children"),
        ...methods[kind],
      },
    });
    const create = (rows: unknown): Element => {
      if (typeof rows !== "function") throw new TypeError("chart expects a row snapshot callback");
      const element = make();
      element.node.props.rows = rows;
      return element;
    };
    return [kind, { new: create }];
  }),
);

provide("gpui-component", constructors);
