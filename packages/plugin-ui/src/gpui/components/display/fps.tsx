// `gpui-fps`:用 requestAnimationFrame 量帧间隔的性能面板,嵌在树里或挂成整窗浮层。
import { cleanup, type JSX, signal, Text, View, type ViewStyle } from "nsh";
import { phase } from "../../scope";
import { colors } from "../../theme";
import { windowLayers } from "../../window";
import { component, type DrawProps, provide } from "../registry";
import { radius, semantic } from "./look";

const HISTORY = 40;
const PUBLISH_MS = 250;
const DEFAULT_BUDGET = 1000 / 60;
const BAR_HEIGHT = 24;

// 历史跨隐藏与重新显示保留；只在有面板挂载时采样。
const frames: number[] = [];
const shown = signal<readonly number[]>([]);
let watchers = 0;
let request: number | undefined;

function watch(): () => void {
  if (watchers++ === 0) {
    let previous: number | undefined;
    let published = 0;
    const tick = (time: number) => {
      if (previous !== undefined) {
        frames.push(time - previous);
        if (frames.length > HISTORY) frames.shift();
        if (time - published >= PUBLISH_MS) {
          published = time;
          shown.set(frames.slice());
        }
      }
      previous = time;
      request = requestAnimationFrame(tick);
    };
    request = requestAnimationFrame(tick);
  }
  return () => {
    if (--watchers === 0) cancelAnimationFrame(request);
  };
}

function Panel(props: { budget: number; style?: ViewStyle; testID?: string }) {
  cleanup(watch());
  const average = () => {
    const list = shown();
    return list.length === 0 ? 0 : list.reduce((sum, ms) => sum + ms, 0) / list.length;
  };
  const tone = (ms: number) => (ms <= props.budget * 1.05 ? semantic("success") : ms <= props.budget * 2 ? semantic("warning") : colors().destructive);
  const summary = () => (average() === 0 ? "-- FPS" : `${Math.round(1000 / average())} FPS · ${average().toFixed(1)} ms`);
  return (
    <View
      testID={props.testID ?? "gpui-fps"}
      role="status"
      accessibilityLabel="Frame rate monitor"
      style={{
        width: 140,
        padding: 8,
        rowGap: 4,
        borderRadius: radius().md,
        borderWidth: 1,
        borderColor: colors().border,
        backgroundColor: colors().surface,
        ...props.style,
      }}
    >
      <Text style={{ color: colors().surface_foreground, fontSize: 12, lineHeight: 16, numberOfLines: 1 }}>{summary()}</Text>
      <View style={{ height: BAR_HEIGHT, flexDirection: "row", alignItems: "flex-end", columnGap: 1, overflow: "hidden" }}>
        <Each of={shown()}>
          {(ms) => (
            <View style={{ width: 2, height: Math.max(2, Math.min(1, ms() / (props.budget * 2)) * BAR_HEIGHT), backgroundColor: tone(ms()) }} />
          )}
        </Each>
      </View>
    </View>
  );
}

const ANCHORS = {
  top_left: { top: 8, alignItems: "flex-start" },
  top_right: { top: 8, alignItems: "flex-end" },
  bottom_left: { bottom: 8, alignItems: "flex-start" },
  bottom_right: { bottom: 8, alignItems: "flex-end" },
  top_center: { top: 8, alignItems: "center" },
  bottom_center: { bottom: 8, alignItems: "center" },
  left_center: { top: 0, bottom: 0, justifyContent: "center", alignItems: "flex-start" },
  right_center: { top: 0, bottom: 0, justifyContent: "center", alignItems: "flex-end" },
} as const;
type Anchor = keyof typeof ANCHORS;

const hud = signal<{ anchor: Anchor; budget: number } | null>(null);
const Hud = (): JSX.Element => (
  <If when={hud()}>
    {(open) => (
      <View style={{ position: "absolute", left: 0, right: 0, paddingLeft: 8, paddingRight: 8, pointerEvents: "box-none", ...ANCHORS[open().anchor] }}>
        <Panel budget={open().budget} />
      </View>
    )}
  </If>
);

function guard(api: string): void {
  const current = phase();
  if (current === "render" || current === "layout")
    throw new TypeError(`${api} is not allowed during the \`${current}\` phase; call it while handling an event or a task`);
}

function show_fps_monitor(options?: unknown): void {
  const api = "show_fps_monitor(options)";
  guard(api);
  if (options !== undefined && options !== null && typeof options !== "object")
    throw new TypeError(`${api} expects an object, such as { anchor: "bottom_left" }`);
  let anchor: Anchor = "top_right";
  let budget = DEFAULT_BUDGET;
  for (const [key, value] of Object.entries(options ?? {})) {
    if (value === undefined || value === null) continue;
    if (key === "anchor") {
      if (typeof value !== "string" || !Object.hasOwn(ANCHORS, value))
        throw new TypeError(`${api}: unknown anchor \`${String(value)}\`; expected one of ${Object.keys(ANCHORS).join(", ")}`);
      anchor = value as Anchor;
    } else if (key === "frame_budget") {
      if (typeof value !== "number" || !(value > 0 && value < 1.8e22))
        throw new TypeError(`${api}: frame_budget must be a positive number of milliseconds that a Duration can hold`);
      budget = value;
    } else throw new TypeError(`unknown option \`${key}\` for ${api}; expected anchor or frame_budget`);
  }
  if (!hud()) windowLayers.update((list) => [...list, Hud]);
  hud.set({ anchor, budget });
}

function hide_fps_monitor(): boolean {
  guard("hide_fps_monitor()");
  if (!hud()) return false;
  hud.set(null);
  windowLayers.update((list) => list.filter((layer) => layer !== Hud));
  return true;
}

const panel = component("fps.Monitor", {
  draw: (props: DrawProps) => (
    <Panel budget={DEFAULT_BUDGET} testID={props.frame.testID} style={{ position: "absolute", top: 8, right: 8, ...props.frame.style }} />
  ),
});

provide("gpui-fps", {
  fps_monitor: () => panel(),
  show_fps_monitor,
  hide_fps_monitor,
  fps_monitor_visible: () => hud() !== null,
});
