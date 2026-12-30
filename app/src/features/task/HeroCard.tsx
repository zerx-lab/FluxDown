// 详情页头部的卡片：图标块、名称、状态，下面接进度与曲线。任务与任务组共用。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { fmt, t } from "../../i18n";
import type { FileKind } from "../../shared/files";
import { usePageState } from "../../shell";
import {
  Card,
  FileTile,
  FlowTrack,
  type FlowTrackProps,
  IconButton,
  isLargeText,
  MetricNumber,
  StatusLine,
  type StatusLineProps,
  Text,
  type TileBadge,
} from "../../ui";
import { toggleSpeedUnit } from "../downloads/speed";
import type { Metric } from "./model";

export interface HeroCardProps extends Pick<StatusLineProps, "status" | "tone" | "note"> {
  name: string;
  kind?: FileKind;
  badge?: TileBadge;
  /** 状态下面的内容。 */
  children?: JSX.Element;
  /** 接在卡片下边缘的内容，左右没有边距。 */
  bottom?: JSX.Element;
  /** 名称是 `<testID>-name`，状态是 `<testID>-state`。 */
  testID: string;
}

export function HeroCard(props: HeroCardProps): JSX.Element {
  return (
    <Card>
      <View class="gap-4 p-4">
        <View class="flex-row items-center gap-4">
          <FileTile name={props.name} kind={props.kind} badge={props.badge} />
          <View class="min-w-0 flex-1 gap-1">
            <FileName name={props.name} testID={`${props.testID}-name`} />
            <StatusLine status={props.status} tone={props.tone} note={props.note} testID={`${props.testID}-state`} />
          </View>
        </View>
        {props.children}
      </View>
      {props.bottom}
    </Card>
  );
}

/** 最多两行；放不下时给出展开按钮。按没有截断的同一段文字的高度判断，不猜字数。 */
function FileName(props: { name: string; testID: string }): JSX.Element {
  const expanded = usePageState("nameExpanded", () => false);
  const full = signal(0);
  const shown = signal(0);
  const cut = () => full() > shown() + 1;
  return (
    <View class="flex-row items-start gap-1">
      <View class="min-w-0 flex-1" onLayout={({ bounds }) => shown.set(bounds.size.height)}>
        <Text variant="heading" lines={expanded() ? undefined : 2} selectable testID={props.testID}>
          {props.name}
        </Text>
        <View
          class="absolute left-0 right-0 top-0 opacity-0"
          style={{ pointerEvents: "none" }}
          accessibilityElementsHidden
          onLayout={({ bounds }) => full.set(bounds.size.height)}
        >
          <Text variant="heading">{props.name}</Text>
        </View>
      </View>
      <If when={cut() || expanded()}>
        <View class="-my-3 -mr-3">
          <IconButton
            tone="muted"
            icon={expanded() ? "chevron-up" : "chevron-down"}
            label={t(expanded() ? "appTaskNameCollapse" : "appTaskNameExpand")}
            onPress={() => expanded.set(!expanded())}
            testID={`${props.testID}-toggle`}
          />
        </View>
      </If>
    </View>
  );
}

export interface ProgressBlockProps extends Omit<FlowTrackProps, "variant"> {
  /** 左上角的大数字；还什么都没下载时为 null。 */
  metric: Metric | null;
  /** 右上角，字节 / 秒；没有在传输时为 null。 */
  speed: number | null;
  /** 主机断开了，`speed` 是断开前的数值。 */
  stale?: boolean;
  /** 左下角：已下载与总大小。 */
  amount: string;
  /** 右下角：剩余时间；算不出时为 null。 */
  etaSeconds: number | null;
}

/** 进度条在中间，上面是走了多少、多快，下面是多大、还要多久。 */
export function ProgressBlock(props: ProgressBlockProps): JSX.Element {
  const speed = () => fmt.speedParts(props.speed ?? 0);
  return (
    <View class="gap-2 self-stretch">
      <If when={props.metric}>
        {(metric) => (
          // 大字号固定分两行：按放不放得下换行的话，速度的位数一变，下面就跟着跳。
          <View class={isLargeText() ? "" : "flex-row items-end justify-between gap-4"}>
            <MetricNumber value={metric().value} unit={metric().unit} />
            <If when={props.speed !== null}>
              {/* 按钮比文字高，往下移到两个数字的基线对齐。 */}
              <View class={isLargeText() ? "" : "-mb-2"}>
                <MetricNumber
                  size="heading"
                  tone={props.stale ? "muted" : "primary"}
                  value={speed().value}
                  unit={speed().unit}
                  onPress={toggleSpeedUnit}
                  accessibilityHint={t("appTaskSpeedUnitHint")}
                />
              </View>
            </If>
          </View>
        )}
      </If>
      {/* 大小未知又停着：没有可画的进度。 */}
      <If when={props.value !== null || props.state === "running"}>
        <FlowTrack
          variant="bar"
          id={props.id}
          value={props.value}
          totalBytes={props.totalBytes}
          segments={props.segments}
          state={props.state}
          accessibilityLabel={props.accessibilityLabel}
          testID={props.testID}
        />
      </If>
      <If when={props.amount !== "" || props.etaSeconds !== null}>
        <View class={isLargeText() ? "" : "flex-row justify-between gap-4"}>
          <Text variant="meta" tone="muted" numeric class="shrink">
            {props.amount}
          </Text>
          <If when={props.etaSeconds}>
            {(seconds) => (
              <Text variant="meta" tone="muted" numeric>
                {t("appTaskRemaining", { time: fmt.eta(seconds()) })}
              </Text>
            )}
          </If>
        </View>
      </If>
    </View>
  );
}
