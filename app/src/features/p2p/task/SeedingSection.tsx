// 任务详情「做种」：分享率、时长、停止与继续、停止条件。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { fmt, t, translate } from "../../../i18n";
import { canResumeSeeding, canSetSuperSeeding, isSeeding, loadSeedLimit, type SeedLimitKind } from "../../../shared/downloads";
import type { TaskDto } from "../../../shared/protocol";
import { router } from "../../../shell";
import { session, task, taskView } from "../../../store";
import { Banner, Button, Card, MetricNumber, Row, Section, Text } from "../../../ui";
import { attempt } from "../../group/actions";
import { type SeedLimitId, seedLimitsOf } from "./seedLimits";
import { SEED_LIMITS } from "./SeedLimitSheet";
import { SpeedLimitRow } from "./SpeedLimit";
import { createTaskSwitch } from "./switches";

const STATUS_KEY: Readonly<Record<number, string>> = {
  1: "seedingStatusSeeding",
  2: "seedingStatusRatioReached",
  3: "seedingStatusTimeReached",
  4: "seedingStatusUserStopped",
  5: "seedingStatusDeleted",
  6: "seedingStatusSessionReleased",
  7: "seedingStatusInactiveReached",
  8: "seedingStatusQueued",
};

const LIMIT_IDS = Object.keys(SEED_LIMITS) as SeedLimitId[];

/** 主机把「没能开始做种」也记成「已手动停止」，只能从原文分辨。其余状态码已经说清，不显示原文。 */
const startFailure = (owner: TaskDto): string | null =>
  (owner.seedingStatus === 4 || owner.seedingStatus === 0) &&
  owner.seedingMessage !== "" &&
  owner.seedingMessage !== "stopped by user"
    ? owner.seedingMessage
    : null;

/** 已上传 ÷ 总大小；大小未知时没有意义。 */
export const shareRatio = (owner: Pick<TaskDto, "uploadedBytes" | "totalBytes">): string | null =>
  owner.totalBytes > 0 ? (Math.max(0, owner.uploadedBytes) / owner.totalBytes).toFixed(2) : null;

export function SeedingSection(props: { taskId: string }): JSX.Element {
  return (
    <If when={task(props.taskId)}>
      {(owner) => (
        <View class="gap-6 self-stretch">
          <Progress owner={owner()} />
          <Limits owner={owner()} />
        </View>
      )}
    </If>
  );
}

function Progress(props: { owner: TaskDto }): JSX.Element {
  const busy = signal(false);
  const view = () => taskView(props.owner.taskId);
  const seeding = () => {
    const current = view();
    return current !== undefined && isSeeding(current);
  };
  const resumable = () => {
    const current = view();
    return current !== undefined && canResumeSeeding(current);
  };
  const status = () => {
    if (view()?.state !== "completed") return t("appPeerSeedLater");
    return translate(
      startFailure(props.owner) === null ? (STATUS_KEY[props.owner.seedingStatus] ?? "seedingStatusNone") : "seedingStatusNone",
    );
  };
  const run = async (action: () => Promise<unknown>) => {
    busy.set(true);
    await attempt(action);
    busy.set(false);
  };
  return (
    <Card padding="md">
      <View class="gap-4">
        <View class="gap-1">
          <Text variant="meta" tone="muted">
            {t("seedRatio")}
          </Text>
          <MetricNumber
            value={shareRatio(props.owner) ?? "—"}
            unit={t("btSeedRatioUnit")}
            accessibilityLabel={`${t("seedRatio")} ${shareRatio(props.owner) ?? "—"}`}
          />
          <Text>{status()}</Text>
          <Text variant="meta" tone="muted" numeric>
            {[
              `${t("uploadedTotal")} ${fmt.bytes(Math.max(0, props.owner.uploadedBytes))}`,
              ...((view()?.uploadSpeed ?? 0) > 0 ? [fmt.speed(view()?.uploadSpeed ?? 0)] : []),
              ...(props.owner.seedingTimeSecs > 0 ? [`${t("seedTime")} ${fmt.duration(props.owner.seedingTimeSecs)}`] : []),
            ].join(" · ")}
          </Text>
        </View>
        <If when={startFailure(props.owner)}>
          {(detail) => <Banner tone="warning" title={t("appPeerSeedStartFailed")} detail={detail()} />}
        </If>
        <If when={seeding()}>
          <Button
            block
            variant="secondary"
            icon="pause"
            label={t("btSeedStopSeeding")}
            busy={busy()}
            disabled={session.readonly()}
            onPress={() => void run(() => session.rpc.daemon.task.pause({ taskId: props.owner.taskId }))}
          />
        </If>
        <If when={resumable()}>
          <Button
            block
            icon="play"
            label={t("seedingResume")}
            busy={busy()}
            disabled={session.readonly()}
            onPress={() => void run(() => session.rpc.daemon.task.resume({ taskId: props.owner.taskId }))}
          />
        </If>
      </View>
    </Card>
  );
}

function limitText(kind: SeedLimitKind, raw: number): string {
  const field = loadSeedLimit(kind, raw);
  if (field.mode === "global") return t("btSeedLimitsModeGlobal");
  if (field.mode === "unlimited") return t("btSeedLimitsModeUnlimited");
  return kind === "ratio" ? `${field.text} ${t("btSeedRatioUnit")}` : fmt.duration(raw * 60);
}

function Limits(props: { owner: TaskDto }): JSX.Element {
  const superSeeding = () => {
    const current = taskView(props.owner.taskId);
    return current !== undefined && canSetSuperSeeding([current]);
  };
  const taskId = untracked(() => props.owner.taskId);
  const superSwitch = createTaskSwitch(
    () => props.owner.btSuperSeeding,
    (calls, enabled) => calls.setSuperSeeding({ taskId, enabled }),
  );
  return (
    <>
      <Section title={t("appPeerSeedStopWhen")} footer={t("appPeerSeedStopHint")}>
        <Each of={LIMIT_IDS} key={(id) => id}>
          {(id) => (
            <Row
              title={t(SEED_LIMITS[id()].label)}
              value={limitText(SEED_LIMITS[id()].kind, seedLimitsOf(session.hostId(), props.owner.taskId, props.owner)[id()])}
              accessory="menu"
              readOnly={session.readonly()}
              onPress={() => router.present({ name: "btSeedLimit", taskId: props.owner.taskId, limit: id() })}
              testID={`seed-${id()}`}
            />
          )}
        </Each>
      </Section>
      <Section title={t("appPeerUpload")}>
        <SpeedLimitRow taskId={props.owner.taskId} kind="upload" />
        <If when={superSeeding()}>
          <Row
            title={t("btSuperSeeding")}
            description={t("btSuperSeedingDesc")}
            toggle={superSwitch}
            readOnly={session.readonly()}
          />
        </If>
      </Section>
    </>
  );
}
