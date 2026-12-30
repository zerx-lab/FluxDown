// 传输面板（DESIGN §4.1）：总速度、最近一分钟的曲线，以及每个任务的流线。没有传输时整块不存在。
import type { JSX } from "nsh";
import { computed, createAnimatedValue, effect, reduceMotion, untracked, View } from "nsh";
import { fmt, t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import { localKey } from "../../shared/downloads";
import type { TaskDto } from "../../shared/protocol";
import { router, selections, transferNotes, usePageState } from "../../shell";
import type { TransferTotals } from "../../store";
import { downloads, session, task, taskRuntime, taskView, transfers } from "../../store";
import { animateNextUpdate } from "../../theme";
import {
  Arrival,
  Button,
  Card,
  FlowTrack,
  type FlowState,
  Icon,
  isLargeText,
  isShort,
  MetricNumber,
  PAGE_MARGIN,
  RoundButton,
  SpeedSparkline,
  Text,
} from "../../ui";
import { isJustCreated } from "../newtask/created";
import { pauseAll } from "./actions";
import { RowFrame, readerActions, type RowContext } from "./RowFrame";
import { taskRowActions } from "./rowActions";
import { displayName, progressOf, transferLine } from "./rowText";
import { toggleSpeedUnit, useTotalSpeed } from "./speed";

/** 默认展示的任务数，其余收起。 */
const COLLAPSED = 4;
/** 建好多久之内算刚新建的。 */
const FRESH_SECS = 20;
/** 新建的任务亮多久，与 `isJustCreated` 为真的时长相同；先停留再退去，给人时间找到它。 */
const GLOW = { frames: [1, 1, 0], ms: 1600 };
const DAY = 24 * 60 * 60;

const FLOW: Record<DownloadTaskView["state"], FlowState> = {
  downloading: "running",
  pending: "waiting",
  paused: "paused",
  failed: "failed",
  completed: "done",
};

export function TransferPanel(props: RowContext): JSX.Element {
  const expanded = usePageState("transfers-expanded", () => false);
  const openedAt = Math.floor(Date.now() / 1000);
  const ids = () => downloads.panel();
  const hidden = () => ids().length - COLLAPSED;
  const toggle = () => {
    animateNextUpdate();
    expanded.update((open) => !open);
  };
  // 新任务排在名单末尾，可能全被收起；展开，让用户看到刚建的那个。
  const tucked = computed(() => ids().findIndex(isJustCreated) >= COLLAPSED);
  effect(() => {
    if (tucked() && !untracked(expanded)) untracked(toggle);
  });
  // 打开页面时就在传输的、暂停后继续的都不是新任务；主机时钟偏快时宁可不播放入场。
  const fresh = (taskId: string) => {
    const createdAt = taskView(taskId)?.createdAtSecs ?? 0;
    return createdAt >= openedAt && Math.abs(Date.now() / 1000 - createdAt) < FRESH_SECS;
  };
  return (
    <If when={ids().length > 0}>
      <View class={`pt-4 ${PAGE_MARGIN}`}>
        <Card testID="transfers">
          <Summary />
          <Each of={expanded() ? ids() : ids().slice(0, COLLAPSED)} key={(taskId) => taskId}>
            {(taskId) => (
              <Arrival fresh={fresh(taskId())}>
                <Transfer taskId={taskId()} picks={props.picks} hold={props.hold} />
                <If when={isJustCreated(taskId())}>
                  <CreatedGlow taskId={taskId()} />
                </If>
              </Arrival>
            )}
          </Each>
          <If when={hidden() > 0}>
            <View class="items-center pb-2">
              <Button
                variant="ghost"
                size="sm"
                icon={expanded() ? "chevron-up" : "chevron-down"}
                label={expanded() ? t("mobileCollapse") : t("appPanelMore", { n: hidden() })}
                onPress={toggle}
                testID="transfers-more"
              />
            </View>
          </If>
        </Card>
      </View>
    </If>
  );
}

/** 刚建好的任务亮一次（DESIGN §5）。盖在行上面：行的滑动层是不透明底，垫在后面会被挡住。 */
function CreatedGlow(props: { taskId: string }): JSX.Element {
  const glow = createAnimatedValue(1);
  if (!untracked(reduceMotion)) void glow.keyframes(GLOW.frames, { duration: GLOW.ms, easing: "easeOut" });
  return (
    <View
      class="absolute inset-0 bg-primary/15"
      style={{ opacity: glow, pointerEvents: "none" }}
      accessibilityElementsHidden
      testID={`created-${props.taskId}`}
    />
  );
}

function Summary(): JSX.Element {
  const samples = useTotalSpeed();
  // 最后一个任务完成后面板还停留片刻，此时保持最后的数值，不闪出 0 B/s。
  let last: TransferTotals = untracked(() => transfers());
  const totals = () => {
    const now = transfers();
    if (now.count > 0) last = now;
    return last;
  };
  const speed = () => fmt.speedParts(totals().downloadBps);
  const line = () => {
    const { count, etaSeconds } = totals();
    const parts = [t("appPanelCount", { n: count })];
    if (etaSeconds !== null && !session.readonly()) {
      const eta = fmt.eta(etaSeconds);
      parts.push(etaSeconds > DAY ? eta : t("groupEtaRemaining", { eta }));
    }
    return [...parts, ...transferNotes(totals())].join(" · ");
  };
  return (
    <View class="gap-1 px-4 pb-1 pt-3">
      <View class={isShort() ? "flex-row flex-wrap items-center justify-between gap-x-3" : isLargeText() ? "gap-2" : "flex-row items-center gap-4"}>
        <MetricNumber
          value={speed().value}
          unit={speed().unit}
          size={isShort() ? "heading" : "metric"}
          tone={session.readonly() ? "muted" : "default"}
          onPress={toggleSpeedUnit}
          accessibilityLabel={t("appSpeedLabel", { speed: `${speed().value} ${speed().unit}` })}
          accessibilityHint={t("appSpeedUnitHint")}
          testID="total-speed"
        />
        <If when={isShort()} else={<SpeedSparkline samples={samples()} />}>
          <PauseAll />
        </If>
      </View>
      <View class="flex-row flex-wrap items-center justify-between gap-x-3">
        <Text variant="meta" tone="muted" numeric class={`min-w-0 shrink grow ${isLargeText() ? "basis-full" : "basis-40"}`} testID="total-line">
          {line()}
        </Text>
        <If when={!isShort()}>
          <PauseAll />
        </If>
      </View>
    </View>
  );
}

function PauseAll(): JSX.Element {
  return (
    <View class={`max-w-full ${isLargeText() && !isShort() ? "-ml-3" : "-mr-3"}`}>
      <Button
        variant="ghost"
        size="sm"
        icon="pause"
        label={t("pauseAll")}
        disabled={session.readonly()}
        onPress={() => void pauseAll()}
        testID="pause-all"
      />
    </View>
  );
}

function Transfer(props: RowContext & { taskId: string }): JSX.Element {
  return (
    <If when={task(props.taskId)}>
      {(dto) => (
        <If when={taskView(props.taskId)}>
          {(view) => <LoadedTransfer dto={dto()} view={view()} picks={props.picks} hold={props.hold} />}
        </If>
      )}
    </If>
  );
}

function LoadedTransfer(props: RowContext & { dto: TaskDto; view: DownloadTaskView }): JSX.Element {
  const view = () => props.view;
  const runtime = () => taskRuntime(view().taskId);
  const name = () => displayName(view());
  const done = () => view().state === "completed";
  /** 引擎在等用户选画质、文件等，选好之前不会继续。 */
  const request = () => selections.waiting().find((item) => item.taskId === view().taskId);
  const line = () => (request() === undefined ? transferLine(view(), runtime()) : t("appWaiting"));
  const actions = () => taskRowActions(props.dto);
  const spoken = () => readerActions(actions());
  const open = () => router.open({ name: "task", taskId: view().taskId });
  const shown = () => {
    const detail = router.detail();
    return detail?.name === "task" && detail.taskId === view().taskId;
  };
  return (
    <RowFrame
      id={localKey(view().taskId)}
      keys={[localKey(view().taskId)]}
      name={name()}
      label={`${name()}, ${line()}`}
      actions={actions()}
      surface="card"
      fixed={done()}
      picks={props.picks}
      hold={props.hold}
    >
      <View class={`pb-4 ${shown() ? "bg-primary-soft" : ""}`}>
        <View class="flex-row items-center">
          <View
            class="min-h-14 min-w-0 flex-1 justify-center gap-0.5 py-2 pl-4 pr-3 transition-colors duration-120 ease-out active:bg-muted"
            onPress={open}
            accessible
            role="button"
            accessibilityLabel={name()}
            accessibilityDescription={line()}
            accessibilityActions={spoken().map(({ label }) => ({ name: label, label }))}
            onAccessibilityAction={({ actionName }) => spoken().find(({ label }) => label === actionName)?.onTrigger()}
            testID={`transfer-${view().taskId}`}
          >
            <Text variant="body-strong" lines={1} ellipsis="middle">
              {name()}
            </Text>
            <Text variant="meta" tone={request() === undefined ? "muted" : "warning"} numeric>
              {line()}
            </Text>
          </View>
          <If when={!props.picks.active()}>
            <View class="shrink-0 pr-4">
              <If
                when={request()}
                else={
                  <If when={done() ? null : actions().main} else={<Finished />}>
                    {(action) => (
                      <RoundButton
                        icon={action().icon}
                        label={`${action().label} ${name()}`}
                        disabled={action().reason !== null}
                        onPress={() => void action().run()}
                        testID={`transfer-main-${view().taskId}`}
                      />
                    )}
                  </If>
                }
              >
                {(waiting) => (
                  <RoundButton
                    icon="list-checks"
                    label={`${t("appWaitingAction")} ${name()}`}
                    onPress={() => selections.resume(waiting().requestId)}
                    testID={`transfer-choose-${view().taskId}`}
                  />
                )}
              </If>
            </View>
          </If>
        </View>
        <View class="px-4">
          <FlowTrack
            id={view().taskId}
            value={done() ? 1 : progressOf(view(), runtime())}
            totalBytes={view().sizeBytes > 0 ? view().sizeBytes : undefined}
            segments={runtime()?.segments}
            state={FLOW[view().state]}
            accessibilityLabel={t("appTaskProgressLabel", { name: name() })}
            testID={`flow-${view().taskId}`}
          />
        </View>
      </View>
    </RowFrame>
  );
}

/** 流线走满后停留的那一刻：按钮的位置换成勾，尺寸不变。 */
function Finished(): JSX.Element {
  return (
    <View class="size-11 items-center justify-center">
      <Icon name="check" size={24} tone="success" />
    </View>
  );
}
