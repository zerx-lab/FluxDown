// 队列列表，以及与全部队列有关的两项：新建下载放入哪个队列、全部完成后做什么。
import type { JSX } from "nsh";
import { View } from "nsh";
import { t } from "../../i18n";
import { activeComputed, HostScoped, OfflineNotice, router } from "../../shell";
import { daemonField, hosts, queueCount, session } from "../../store";
import { Page, Row, Section, Skeleton, StatusDot } from "../../ui";
import { DefaultQueueRow } from "./DefaultQueueRow";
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
  return (
    <Page
      title={t("setShowSidebarQueues")}
      variant="pushed"
      actions={[
        { id: "queue-create", icon: "plus", label: t("createQueueAction"), disabled: session.readonly(), onPress: () => router.present({ name: "queueName" }) },
      ]}
    >
      <OfflineNotice />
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
        <DefaultQueueRow />
        <PowerRow />
      </Section>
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
