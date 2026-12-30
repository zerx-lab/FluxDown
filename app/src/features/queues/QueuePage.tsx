// 一个队列：启停、等待顺序、限制、定时、新任务的默认值。改动立即生效，只有定时要一起保存。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import type { QueueDto } from "../../shared/protocol";
import { HostScoped, OfflineNotice, offlineReason, router, useClosePage, usePageHost, usePageState } from "../../shell";
import { daemonField, session } from "../../store";
import { type ActionEntry, Button, EmptyState, Page, Row, Section, Skeleton, StatusDot } from "../../ui";
import { deleteQueue, setRunning } from "./actions";
import { createQueueEditor, type QueueEditor } from "./editor";
import { isBuiltin, isMain } from "./model";
import { DefaultsSection } from "./DefaultsSection";
import { LimitsSection } from "./LimitsSection";
import { OrderSection } from "./OrderSection";
import { useScheduleDraft } from "./scheduleDraft";
import { ScheduleSection } from "./ScheduleSection";
import { labelOf } from "./text";

export function QueuePage(props: { params: { queueId: string } }): JSX.Element {
  const { queueId } = untracked(() => props.params);
  // 换了主机就离开：主队列每台主机都有，留着会把这边的改动当成那边的。
  const hostId = untracked(usePageState("host", () => untracked(() => session.hostId())));
  const closePage = useClosePage();
  effect(() => {
    if (session.hostId() !== hostId) untracked(closePage);
  });
  return <HostScoped>{() => <Queue queueId={queueId} hostId={hostId} onRemoved={closePage} />}</HostScoped>;
}

function Queue(props: { queueId: string; hostId: string; onRemoved: () => void }): JSX.Element {
  const { queueId, hostId, onRemoved } = untracked(() => ({ ...props }));
  const host = usePageHost();
  const editor = createQueueEditor(queueId, hostId);
  const { queue } = editor;
  const schedule = useScheduleDraft(editor, queueId, hostId);
  const menu = (): ActionEntry[] => {
    const offline = offlineReason(host)?.title;
    const blocked = { disabled: offline !== undefined, detail: offline };
    return [
      {
        id: "rename",
        label: t("renameTask"),
        icon: "pencil",
        ...blocked,
        onSelect: () => router.present({ name: "queueName", queueId }),
      },
      "divider",
      { id: "delete", label: t("deleteQueueAction"), icon: "trash-2", destructive: true, ...blocked, onSelect: () => void remove() },
    ];
  };
  const remove = async () => {
    const current = untracked(queue);
    if (current === undefined || !(await deleteQueue(current))) return;
    schedule.discard();
    onRemoved();
  };

  return (
    <Page
      title={queue() === undefined ? t("setShowSidebarQueues") : labelOf(queue()!)}
      variant="pushed"
      actions={
        queue() !== undefined && !isBuiltin(queueId)
          ? [{ id: "queue-menu", icon: "ellipsis", label: t("detailActionMore"), menu: menu() }]
          : undefined
      }
    >
      <OfflineNotice />
      <If when={queue()} else={<Missing leaving={session.hostId() !== hostId} />}>
        {(current) => (
          <View class="gap-6">
            <StateSection queue={current()} />
            <OrderSection queue={current()} />
            <LimitsSection queue={current()} editor={editor} />
            <If when={!isMain(queueId)}>
              <ScheduleSection draft={schedule} error={editor.error} />
            </If>
            <DefaultsSection queue={current()} editor={editor} />
          </View>
        )}
      </If>
    </Page>
  );
}

export interface QueueSectionProps {
  queue: QueueDto;
  editor: QueueEditor;
}

function StateSection(props: { queue: QueueDto }): JSX.Element {
  const hint = () => {
    if (isMain(props.queue.queueId)) return t("mainQueueAlwaysRunningHint");
    return t(props.queue.isRunning ? "appQueueStopHint" : "appQueueStoppedHint");
  };
  const busy = signal(false);
  const toggle = async () => {
    if (untracked(busy)) return;
    busy.set(true);
    await setRunning(props.queue.queueId, !props.queue.isRunning);
    busy.set(false);
  };
  return (
    <Section>
      <Row
        title={t(props.queue.isRunning ? "queueRunningBadge" : "queueStoppedBadge")}
        description={hint()}
        leading={<StatusDot status={props.queue.isRunning ? "success" : "idle"} />}
        trailing={
          <If when={!isMain(props.queue.queueId)}>
            <Button
              size="sm"
              variant={props.queue.isRunning ? "secondary" : "primary"}
              icon={props.queue.isRunning ? "pause" : "play"}
              label={t(props.queue.isRunning ? "stopQueueAction" : "startQueueAction")}
              busy={busy()}
              disabled={session.readonly()}
              onPress={() => void toggle()}
              testID="queue-toggle"
            />
          </If>
        }
        testID="queue-state"
      />
    </Section>
  );
}

function Missing(props: { leaving: boolean }): JSX.Element {
  return (
    <If
      when={!props.leaving && daemonField("queues") !== undefined}
      else={
        <View class="gap-4">
          <Skeleton height={72} />
          <Skeleton height={160} />
        </View>
      }
    >
      <EmptyState icon="layers" title={t("appQueueGone")} message={t("appQueueGoneMessage")} actions={[{ label: t("back"), onPress: () => router.pop() }]} />
    </If>
  );
}
