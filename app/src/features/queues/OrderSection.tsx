// 等待顺序：拖动或「上移 / 下移」，立即保存。一次只画一段，排序时仍提交全部任务的次序。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, t } from "../../i18n";
import type { QueueDto, TaskDto } from "../../shared/protocol";
import { TASK_STATUS } from "../../shared/protocol";
import { activeComputed, reasonOf, router, toast } from "../../shell";
import { daemonField, session, startableTasks } from "../../store";
import { FileIcon, ReorderList, Row, Section } from "../../ui";
import { nameOrLink } from "../task/name";
import { pendingOrders, saveOrder } from "./actions";
import { waitingTasks } from "./model";
import { hostName } from "./text";

const STEP = 30;

const nameOf = (task: TaskDto): string => nameOrLink(task.fileName, task.url);

export function OrderSection(props: { queue: QueueDto }): JSX.Element {
  const limit = signal(STEP);
  const tasks = activeComputed(() => {
    const { queueId, isRunning } = props.queue;
    return waitingTasks(startableTasks(queueId), { queueId, isRunning }, daemonField("queuePositions") ?? [], pendingOrders());
  });
  const shown = () => tasks().slice(0, limit());
  const hidden = () => tasks().length - shown().length;

  const reorder = async (visible: readonly TaskDto[]) => {
    const rest = untracked(tasks).slice(visible.length);
    const host = hostName();
    try {
      await saveOrder(props.queue.queueId, [...visible, ...rest]);
    } catch (error) {
      Haptics.notification("error");
      toast.show({ tone: "error", text: reasonOf(error, host) });
    }
  };

  const detail = (task: TaskDto) => {
    const size = task.totalBytes > 0 ? fmt.bytes(task.totalBytes) : t("unknownSize");
    return task.status === TASK_STATUS.paused ? `${t("statusPaused")} · ${size}` : size;
  };
  const footer = () => {
    if (tasks().length < 2) return undefined;
    return t(props.queue.isRunning ? "appQueueOrderRunning" : "queueTasksOrderHint");
  };

  return (
    <Section title={t("appQueueOrder")} footer={footer()} testID="queue-order">
      <If when={tasks().length > 0} else={<Row title={t("queueNoPendingTasks")} readOnly />}>
        <ReorderList
          items={shown()}
          keyOf={(task) => task.taskId}
          labelOf={nameOf}
          disabled={session.readonly()}
          onReorder={(items) => void reorder(items)}
        >
          {(task, index) => (
            <Row
              title={nameOf(task())}
              description={detail(task())}
              leading={<FileIcon name={nameOf(task())} />}
              accessory="none"
              separator={index() > 0}
              onPress={() => router.push({ name: "task", taskId: task().taskId })}
              testID={`waiting-${task().taskId}`}
            />
          )}
        </ReorderList>
        <If when={hidden() > 0}>
          <Row
            title={t("appQueueShowMore", { n: Math.min(STEP, hidden()) })}
            tone="primary"
            accessory="none"
            onPress={() => limit.update((count) => count + STEP)}
            testID="queue-more"
          />
        </If>
      </If>
    </Section>
  );
}
