// 速度：大数字、行内曲线、贴着卡片底边的曲线。曲线每来一个采样整体左移一格，由原生动画推进。
import type { CanvasRenderingContext2D, JSX } from "nsh";
import { Canvas, effect, lifecycle, reduceMotion, signal, Text as BaseText, untracked, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { createRelay } from "./relay";
import { axisMax } from "./scale";
import { Text } from "./Text";

export interface MetricNumberProps {
  /** 已格式化的数字，如 `12.4`。 */
  value: string;
  /** 单位，小一号写在后面。 */
  unit: string;
  /** `metric`（默认）一屏最多一个；其余用 `heading`。 */
  size?: "metric" | "heading";
  /** 数字的颜色；`primary` 只给正在变化的速度，`muted` 是断线前留下的数值。 */
  tone?: "default" | "primary" | "muted";
  /** 点按切换单位等。 */
  onPress?: () => void;
  /** 读屏名称，默认「数字 单位」。 */
  accessibilityLabel?: string;
  accessibilityHint?: string;
  testID?: string;
}

export function MetricNumber(props: MetricNumberProps): JSX.Element {
  const label = () => props.accessibilityLabel ?? `${props.value} ${props.unit}`;
  return (
    <If when={props.onPress !== undefined} else={<Digits metric={props} label={label()} />}>
      <BaseButton
        onPress={() => props.onPress?.()}
        accessibilityLabel={label()}
        accessibilityHint={props.accessibilityHint}
        testID={props.testID}
        class="min-h-12 shrink justify-center self-start rounded-control transition-colors duration-120 ease-out active:bg-muted"
      >
        <Digits metric={props} label={label()} />
      </BaseButton>
    </If>
  );
}

function Digits(props: { metric: MetricNumberProps; label: string }): JSX.Element {
  const small = () => props.metric.size === "heading";
  // 百分号紧跟数字，其他单位隔一个空格。
  const unit = () => (props.metric.unit === "%" ? "%" : ` ${props.metric.unit}`);
  return (
    <Text variant={small() ? "heading" : "metric"} tone={props.metric.tone} numeric lines={1} fit={0.6} accessibilityLabel={props.label}>
      {props.metric.value}
      <BaseText class={`font-medium text-muted-foreground ${small() ? "text-meta" : "text-heading"}`}>{unit()}</BaseText>
    </Text>
  );
}

/** 曲线显示的采样数：每秒一个，共 60 秒。 */
const WINDOW = 60;
const SAMPLE_MS = 1000;

interface CurveStep {
  samples: readonly number[];
  /** 纵轴上限（字节 / 秒）。 */
  max: number;
  /** 上一画面的纵向比例相对现在的倍数，动画从它走回 1。 */
  stretch: number;
  moving: boolean;
}

interface Curve {
  step: () => CurveStep;
  /** 画折线与其下的淡色面；最新采样在右缘。 */
  draw: (cx: CanvasRenderingContext2D, width: number, top: number, bottom: number) => void;
  /** 在第 `index` 个采样处画竖线与圆点；曲线要停着。 */
  mark: (cx: CanvasRenderingContext2D, index: number, width: number, top: number, bottom: number) => void;
}

const sameSamples = (left: readonly number[], right: readonly number[]): boolean =>
  left.length === right.length && left.every((value, index) => value === right[index]);

/** 新采样从右侧滑入，纵轴比例同时过渡；减少动态效果时直接换成新画面。 */
function createCurve(read: () => readonly number[], limit: () => number): Curve {
  const step = signal<CurveStep>({ samples: [], max: 1, stretch: 1, moving: false });
  const relay = createRelay();
  effect(() => {
    // 右侧之外多留一个，左移时不露出缺口。
    const samples = read().slice(-(WINDOW + 1));
    // 峰值与限速线都不贴着上缘。
    const max = axisMax(Math.max(limit(), ...samples) * 1.05);
    untracked(() => {
      const previous = step();
      const moving =
        previous.samples.length > 1 && !sameSamples(previous.samples, samples) && !reduceMotion() && lifecycle() === "active";
      relay.next(moving ? SAMPLE_MS : 0);
      step.set({ samples, max, stretch: Math.min(4, Math.max(0.25, max / previous.max)), moving });
    });
  });
  return {
    step,
    draw: (cx, width, top, bottom) => {
      const { samples, max, stretch, moving } = step();
      if (samples.length < 2) return;
      const gap = width / (WINDOW - 1);
      const last = samples.length - 1;
      const x = (index: number) => width - (last - index) * gap;
      const y = (index: number) => (-samples[index] / max) * (bottom - top);
      // 经过相邻两点的中点，折角变圆；形状只随位移走，左移时不抖。
      const trace = () => {
        for (let index = 1; index < last; index += 1) {
          cx.quadraticCurveTo(x(index), y(index), (x(index) + x(index + 1)) / 2, (y(index) + y(index + 1)) / 2);
        }
        cx.lineTo(x(last), y(last));
      };
      cx.save();
      cx.translate(moving ? relay.between(gap, 0) : 0, bottom);
      cx.scale(1, moving && stretch !== 1 ? relay.between(stretch, 1) : 1);
      cx.beginPath();
      cx.moveTo(x(0), 0);
      cx.lineTo(x(0), y(0));
      trace();
      cx.lineTo(x(last), 0);
      cx.closePath();
      cx.globalAlpha = 0.14;
      cx.fill();
      cx.globalAlpha = 1;
      cx.beginPath();
      cx.moveTo(x(0), y(0));
      trace();
      cx.lineWidth = 2;
      cx.lineCap = "round";
      cx.lineJoin = "round";
      cx.stroke();
      cx.restore();
    },
    mark: (cx, index, width, top, bottom) => {
      const { samples, max } = step();
      const last = samples.length - 1;
      const value = samples[index];
      if (value === undefined || last < 1) return;
      const x = width - (last - index) * (width / (WINDOW - 1));
      // 折角磨圆之后，曲线经过的是相邻三点的加权平均，圆点要落在线上。
      const level =
        index === 0 || index === last ? value : value * 0.75 + ((samples[index - 1] ?? value) + (samples[index + 1] ?? value)) * 0.125;
      const y = bottom - (level / max) * (bottom - top);
      cx.globalAlpha = 0.4;
      cx.fillRect(x - 0.5, 0, 1, bottom);
      cx.globalAlpha = 0.25;
      cx.beginPath();
      cx.arc(x, y, 9, 0, Math.PI * 2);
      cx.fill();
      cx.globalAlpha = 1;
      cx.beginPath();
      cx.arc(x, y, 4, 0, Math.PI * 2);
      cx.fill();
    },
  };
}

export interface SpeedSparklineProps {
  /** 每秒一个采样（字节 / 秒），最新的在最后；只用最近 60 秒。每次传新数组。 */
  samples: readonly number[];
  /** 旁边没有速度文字时给出。 */
  accessibilityLabel?: string;
}

/** 行内曲线：高 40，宽占满所在的行。 */
export function SpeedSparkline(props: SpeedSparklineProps): JSX.Element {
  const curve = createCurve(
    () => props.samples,
    () => 0,
  );
  return (
    <Canvas
      class="h-10 min-w-0 flex-1 overflow-hidden text-primary"
      accessible={props.accessibilityLabel !== undefined}
      role={props.accessibilityLabel === undefined ? undefined : "image"}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityElementsHidden={props.accessibilityLabel === undefined}
      draw={(cx, size) => {
        cx.fillStyle = "currentColor";
        cx.strokeStyle = "currentColor";
        curve.draw(cx, size.width, 2, size.height - 2);
      }}
    />
  );
}

/** 手指停在曲线的哪一处。 */
export interface ScrubPoint {
  /** 从最新的采样往回数第几个。 */
  back: number;
  /** 曲线上共有几个采样。 */
  count: number;
  /** 字节 / 秒。 */
  speed: number;
}

export interface SpeedStripProps extends SpeedSparklineProps {
  /** 限速（字节 / 秒），画成虚线。 */
  limit?: number | null;
  /** 默认 `primary`：正在传输；已经停下的记录用 `muted`。 */
  tone?: "primary" | "muted";
  /** 读屏一句话：哪一段时间、最高多少。 */
  accessibilityLabel: string;
  /** 给出后可以左右拖动读数；松手时为 null。拖动期间曲线停住。 */
  onScrub?: (point: ScrubPoint | null) => void;
  testID?: string;
}

/** 曲线上方留空占的比例。 */
const STRIP_HEADROOM = 0.3;

/** 卡片底部的曲线：左右与下边都到卡片边缘，圆角由卡片裁。放在没有内边距的 `Card` 或 `Section` 末尾。 */
export function SpeedStrip(props: SpeedStripProps): JSX.Element {
  /** 拖动期间停住的画面。 */
  const held = signal<readonly number[] | null>(null);
  const picked = signal<number | null>(null);
  let width = 0;
  const curve = createCurve(
    () => held() ?? props.samples,
    () => props.limit ?? 0,
  );
  const pick = (x: number) => {
    const { samples } = curve.step();
    const last = samples.length - 1;
    if (last < 1 || width <= 0) return;
    const back = Math.round(((width - x) / width) * (WINDOW - 1));
    const index = Math.max(0, last - (WINDOW - 1), Math.min(last, last - back));
    if (index === picked()) return;
    picked.set(index);
    Haptics.selection();
    props.onScrub?.({ back: last - index, count: samples.length, speed: samples[index] ?? 0 });
  };
  const release = () => {
    held.set(null);
    picked.set(null);
    props.onScrub?.(null);
  };
  const scrubs = () => props.onScrub !== undefined;
  return (
    <View
      class="h-16 self-stretch"
      accessible
      role="image"
      accessibilityLabel={props.accessibilityLabel}
      testID={props.testID}
      onLayout={({ bounds }) => {
        width = bounds.size.width;
      }}
      // 竖着滑仍是滚动页面。
      panActivation={scrubs() ? { activeOffsetX: 6, failOffsetY: 10 } : undefined}
      onResponderGrant={
        scrubs()
          ? (event) => {
              held.set(curve.step().samples);
              pick(event.locationX);
            }
          : undefined
      }
      onResponderMove={scrubs() ? (event) => pick(event.locationX) : undefined}
      onResponderRelease={scrubs() ? release : undefined}
      onResponderTerminate={scrubs() ? release : undefined}
    >
      <Canvas
        class={`absolute inset-0 ${props.tone === "muted" ? "text-muted-foreground" : "text-primary"}`}
        draw={(cx, size) => {
          cx.fillStyle = "currentColor";
          cx.strokeStyle = "currentColor";
          // 上面留空：速度平稳时线会一直贴着峰值，不留就成了一整块。
          curve.draw(cx, size.width, size.height * STRIP_HEADROOM, size.height);
          const index = picked();
          if (index !== null) curve.mark(cx, index, size.width, size.height * STRIP_HEADROOM, size.height);
        }}
      />
      <If when={props.limit}>
        {(limit) => (
          <View
            class="absolute left-0 right-0 border-t border-dashed border-warning"
            style={{ bottom: `${(limit() / curve.step().max) * (1 - STRIP_HEADROOM) * 100}%`, pointerEvents: "none" }}
          />
        )}
      </If>
    </View>
  );
}
