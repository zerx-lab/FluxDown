// 队列列表，以及与全部队列有关的两项：新建下载放入哪个队列、全部完成后做什么。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { t, translate } from "../../i18n";
import { queueLabelById } from "../../shared/downloads";
import { activeComputed, HostScoped, reasonOf, router } from "../../shell";
import { daemonField, hosts, queueCount, session, settings } from "../../store";
import { Badge, Page, Row, Section, SelectSheet, Skeleton, StatusDot } from "../../ui";
import { defaultQueueId } from "./actions";
import { byPosition } from "./model";
import { PowerRow } from "./PowerRow";
import { labelOf, summaryOf } from "./text";

export function QueuesPage(): JSX.Element {
  return <HostScoped>{() => <Queues />}</HostScoped>;
}

function Queues(): JSX.Element {
  const queues = activeComputed(() => {
    const listed = daemonField("queues");
    return listed && byPosition(listed);
  });
  const choosing = signal(false);
  const defaultError = () => {
    const error = settings.error("default_queue_id");
    return error === null ? null : reasonOf(error, hosts.current().name);
  };

  return (
    <Page
      title={t("sidebarQueues")}
      variant="pushed"
      actions={[
        { id: "queue-create", icon: "plus", label: t("createQueueAction"), disabled: session.readonly(), onPress: () => router.present({ name: "queueName" }) },
      ]}
    >
      <Section title={t("appQueueOn", { host: hosts.name(session.hostId()) })}>
        <If when={queues()} else={<Placeholder />}>
          {(listed) => (
            <Each of={listed()} key={(queue) => queue.queueId}>
              {(queue) => (
                <Row
                  title={labelOf(queue())}
                  description={summaryOf(queue(), queueCount(queue().queueId))}
                  leading={<StatusDot status={queue().isRunning ? "success" : "idle"} />}
                  onPress={() => router.push({ name: "queue", queueId: queue().queueId })}
                  testID={`queue-${queue().queueId}`}
                />
              )}
            </Each>
          )}
        </If>
      </Section>
      <Section>
        <Row
          title={t("appQueueNewDownloads")}
          description={t("defaultQueueSettingDesc")}
          value={queueLabelById(translate, daemonField("queues") ?? [], defaultQueueId())}
          accessory="menu"
          readOnly={session.readonly()}
          error={defaultError()}
          onPress={() => choosing.set(true)}
          testID="queue-default"
        />
        <PowerRow />
      </Section>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("appQueueNewDownloads")}
        options={(queues() ?? []).map((queue) => ({ key: queue.queueId, label: labelOf(queue), detail: summaryOf(queue, undefined) }))}
        selected={defaultQueueId()}
        onSelect={(queueId) => void settings.set("default_queue_id", queueId)}
      />
    </Page>
  );
}

/** 与真实的两行同高。 */
function Placeholder(): JSX.Element {
  return (
    <View class="gap-6 p-4">
      <Skeleton width="40%" height={20} />
      <Skeleton width="55%" height={20} />
    </View>
  );
}
