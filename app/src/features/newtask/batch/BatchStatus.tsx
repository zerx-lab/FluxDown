// 面板里的批量添加：进度、重试倒计时、停止，结束后没有添加的可以放回表单。
import type { JSX } from "nsh";
import { cleanup, effect, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { launch } from "../../../bridge";
import { t } from "../../../i18n";
import { secondsUntil } from "../../../shared/settings";
import { confirm } from "../../../shell";
import { hosts } from "../../../store";
import { Banner, Button, Icon, ProgressLine, Spinner, Text } from "../../../ui";
import { closeBatch, hideBatch, leaveBatch, type Run, shownRun, type Stage, stopBatch, trackBatch } from "./runs";
import type { Retry } from "./send";
import { missedReason, reasonText } from "./text";

export interface BatchStatusProps {
  /** 把 `run.links` 放回去。由面板决定放在哪里，处理完再关掉这个批次。 */
  onReturn: (run: Run) => void;
  /** 用户放弃了它们，或先去新建别的：回到表单。 */
  onLeave: () => void;
  /** 全部添加成功，调用一次。 */
  onDone: () => void;
  /** 很久没有进展，外部确认窗可以先关掉。 */
  overdue: boolean;
}

/** 「详情」里最多列出的链接数。 */
const MAX_LISTED = 50;

export function BatchStatus(props: BatchStatusProps): JSX.Element {
  // 打开时就有的结果不再震一次；已经全部添加的要收起面板。
  let told = untracked(shownRun)?.stage.step;
  if (told === "done") told = undefined;
  effect(() => {
    const step = shownRun()?.stage.step;
    if (step === told) return;
    told = step;
    if (step === "missed" || step === "unknown") void Haptics.notification("error");
    if (step !== "done") return;
    void Haptics.notification("success");
    untracked(() => props.onDone());
  });
  cleanup(leaveBatch);

  const discard = (run: Run) => {
    closeBatch(run);
    props.onLeave();
  };
  const startAnother = () => {
    hideBatch();
    props.onLeave();
  };
  return (
    <If when={shownRun()}>
      {(run) => (
        <View class="gap-4" testID="batch-status">
          <If when={at(run(), "running")}>
            {(stage) => <Running run={run()} stage={stage()} overdue={props.overdue} onAnother={startAnother} />}
          </If>
          <If when={at(run(), "checking")}>
            <Line icon={<Spinner size={20} accessibilityLabel={null} />} text={t("appBatchChecking")} />
            {/* 主机连不上时要等很久，不能让用户困在这里。 */}
            <If when={launch.surface !== "capture"}>
              <Button block variant="ghost" label={t("appBatchAnother")} onPress={startAnother} testID="batch-another" />
            </If>
          </If>
          <If when={at(run(), "unknown")}>
            {(stage) => (
              <Unknown
                run={run()}
                reason={reasonText(run().hostId, stage().failure)}
                onReturn={() => props.onReturn(run())}
                onAnother={startAnother}
              />
            )}
          </If>
          <If when={at(run(), "missed")}>
            <Missed run={run()} onReturn={() => props.onReturn(run())} onDiscard={() => discard(run())} />
          </If>
          <If when={at(run(), "done")}>
            <Line icon={<Icon name="circle-check" size={20} tone="success" />} text={t("appBatchDone", { n: run().total })} />
          </If>
        </View>
      )}
    </If>
  );
}

function at<S extends Stage["step"]>({ stage }: Run, step: S): Extract<Stage, { step: S }> | null {
  return stage.step === step ? (stage as Extract<Stage, { step: S }>) : null;
}

function Line(props: { icon: JSX.Element; text: string }): JSX.Element {
  return (
    <View
      class="flex-row items-center gap-3 self-stretch py-4"
      accessible
      accessibilityLiveRegion="polite"
      accessibilityLabel={props.text}
    >
      {props.icon}
      <Text class="min-w-0 shrink">{props.text}</Text>
    </View>
  );
}

function Running(props: {
  run: Run;
  stage: Extract<Stage, { step: "running" }>;
  overdue: boolean;
  onAnother: () => void;
}): JSX.Element {
  const title = () => t("appBatchAdding", { host: hosts.name(props.run.hostId) });
  const counts = () => {
    const { done, failed } = props.stage;
    const progress = t("importProgress", { done, total: props.run.total });
    return failed === 0 ? progress : `${progress} · ${t("appBatchFailed", { n: failed })}`;
  };
  /** 第一批有结果之前没有可说的比例。 */
  const value = () => (props.stage.done === 0 && props.stage.retry === null ? null : props.stage.done / props.run.total);
  const advice = () => {
    if (launch.surface !== "capture") return t("appBatchKeepsGoing");
    return t(props.overdue ? "appBatchMayLeave" : "appBatchStayOpen");
  };
  return (
    <>
      <View class="gap-3 self-stretch pt-2">
        <View accessibilityLiveRegion="polite">
          <Text variant="heading">{title()}</Text>
        </View>
        <ProgressLine value={value()} tone={props.stage.retry === null ? "primary" : "warning"} accessibilityLabel={title()} />
        <Text variant="meta" tone="muted" numeric testID="batch-counts">
          {counts()}
        </Text>
        <If when={props.stage.stopping ? null : props.stage.retry}>{(retry) => <Countdown retry={retry()} />}</If>
      </View>
      <Text variant="meta" tone="muted">
        {advice()}
      </Text>
      <Button
        block
        variant="secondary"
        label={props.stage.stopping ? t("importCancelling") : t("appBatchStop")}
        busy={props.stage.stopping}
        onPress={() => stopBatch(props.run)}
        testID="batch-stop"
      />
      <If when={launch.surface !== "capture"}>
        <Button block variant="ghost" label={t("appBatchAnother")} onPress={props.onAnother} testID="batch-another" />
      </If>
    </>
  );
}

function Countdown(props: { retry: Retry }): JSX.Element {
  const now = signal(Date.now());
  const timer = setInterval(() => now.set(Date.now()), 500);
  cleanup(() => clearInterval(timer));
  const text = (time: number) => {
    const { at, attempt, max } = props.retry;
    return t("importRetrying", { seconds: secondsUntil(at, time), attempt, max });
  };
  return (
    // 读屏在每次开始等待时说一遍，不跟着每秒重报。
    <View accessible accessibilityLiveRegion="polite" accessibilityLabel={text(Date.now())} testID="batch-retry">
      <Text variant="meta" tone="warning" numeric>
        {text(now())}
      </Text>
    </View>
  );
}

/** 可能有一部分已经添加，由用户决定。 */
export async function confirmReturnAll(): Promise<boolean> {
  const choice = await confirm({
    title: t("appBatchReturnAllTitle"),
    message: t("appBatchReturnAllMessage"),
    actions: [{ id: "return", label: t("appBatchReturnAll") }],
  });
  return choice === "return";
}

export async function confirmDiscard(run: Run): Promise<boolean> {
  const choice = await confirm({
    title: t("appBatchDiscardTitle", { n: run.links.length }),
    actions: [{ id: "discard", label: t("mobileDiscard"), destructive: true }],
  });
  return choice === "discard";
}

/** 没有添加的原因，以及其余的在哪里。 */
export function missedMessage(run: Run): string {
  const { hostId, links, total } = run;
  const added = total - links.length;
  const reason = missedReason(run);
  return added === 0 ? reason : `${reason}\n${t("appBatchRest", { n: added, host: hosts.name(hostId) })}`;
}

export function listOf({ links }: Run): string {
  const lines = links.slice(0, MAX_LISTED).map((item) => item.key);
  const more = links.length - lines.length;
  return [...lines, ...(more > 0 ? [t("mobileNewDownloadPreviewMore", { n: more })] : [])].join("\n");
}

function Unknown(props: { run: Run; reason: string; onReturn: () => void; onAnother: () => void }): JSX.Element {
  const returnAll = async () => {
    if (await confirmReturnAll()) props.onReturn();
  };
  return (
    <>
      <Banner
        tone="warning"
        title={t("appBatchUnknown", { host: hosts.name(props.run.hostId) })}
        message={`${props.reason}\n${t("appBatchUnknownHint")}`}
      />
      <Button block label={t("mobileRetry")} onPress={() => void trackBatch(props.run.id)} testID="batch-recheck" />
      <Button block variant="ghost" label={t("appBatchReturnAll")} onPress={() => void returnAll()} testID="batch-return-all" />
      <Button block variant="ghost" label={t("appBatchAnother")} onPress={props.onAnother} testID="batch-another" />
    </>
  );
}

function Missed(props: { run: Run; onReturn: () => void; onDiscard: () => void }): JSX.Element {
  const discard = async () => {
    if (await confirmDiscard(props.run)) props.onDiscard();
  };
  return (
    <>
      <Banner
        tone="warning"
        title={t("appBatchMissedOn", { n: props.run.links.length, host: hosts.name(props.run.hostId) })}
        message={missedMessage(props.run)}
        detail={listOf(props.run)}
      />
      <Button block label={t("appBatchReturn")} onPress={props.onReturn} testID="batch-return" />
      <Button block variant="ghost" label={t("mobileDiscard")} onPress={() => void discard()} testID="batch-discard" />
    </>
  );
}
