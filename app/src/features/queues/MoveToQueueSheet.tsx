// 把一个或多个任务移到另一个队列；可以就地新建。没有移动成功的留在面板里说明并重试。
import type { JSX } from "nsh";
import { computed, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import type { QueueDto } from "../../shared/protocol";
import { reasonOf, type SheetControl, type Sheets, toast, usePageHost, useUnsaved } from "../../shell";
import { Badge, Banner, Button, Field, Row, Section, Sheet, Text } from "../../ui";
import { createFailureText, createQueue, type MoveResult, moveTasks, nameProblem } from "./actions";
import { byPosition, queueOf } from "./model";
import { labelOf, summaryOf } from "./text";

export function MoveToQueueSheet(props: { params: Sheets["moveToQueue"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const { taskIds } = untracked(() => props.params);
  const queues = computed(() => byPosition(host.data.daemonField("queues") ?? []));
  /** 所选任务现在各在哪个队列；打开期间被删除的不算。 */
  const here = computed(() => {
    const counts = new Map<string, number>();
    for (const taskId of taskIds) {
      const current = host.data.task(taskId);
      if (current !== undefined) counts.set(queueOf(current), (counts.get(queueOf(current)) ?? 0) + 1);
    }
    return counts;
  });
  const total = () => [...here().values()].reduce((sum, count) => sum + count, 0);
  /** 正在移动到的队列；新建时为空串。 */
  const moving = signal<string | null>(null);
  const failed = signal<{ result: MoveResult; queueId: string; host: string } | null>(null);
  const creating = signal(false);
  const name = signal("");
  const nameError = signal<string | null>(null);
  useUnsaved(
    () => creating() && moving() === null && total() > 0 && name().trim() !== "",
    () => t("queueNameLabel"),
  );

  const move = async (ids: readonly string[], queueId: string) => {
    moving.set(queueId);
    failed.set(null);
    const hostName = untracked(host.name);
    const result = await moveTasks(host, ids, queueId);
    moving.set(null);
    if (result.failed.length > 0) {
      Haptics.notification("error");
      failed.set({ result, queueId, host: hostName });
      if (!untracked(() => props.sheet.open)) toast.show({ tone: "error", text: t("appQueueMoveFailed", { n: result.failed.length }) });
      return;
    }
    props.sheet.onClose();
    if (result.moved === 0) return;
    const target = untracked(queues).find((queue) => queue.queueId === queueId);
    const label = target === undefined ? name().trim() : labelOf(target);
    toast.show({
      tone: "success",
      text: result.moved === 1 ? t("detailQueueMovedToast", { name: label }) : t("appQueueMovedCount", { n: result.moved, name: label }),
    });
  };

  const createAndMove = async () => {
    if (moving() !== null) return;
    const problem = nameProblem(host, name());
    nameError.set(problem);
    if (problem !== null) return;
    moving.set("");
    const hostName = untracked(host.name);
    let created: string;
    try {
      created = await createQueue(host, name());
    } catch (error) {
      Haptics.notification("error");
      const reason = createFailureText(error, hostName);
      nameError.set(reason);
      if (!untracked(() => props.sheet.open)) toast.show({ tone: "error", text: reason });
      moving.set(null);
      return;
    }
    creating.set(false);
    await move(taskIds, created);
  };

  const everyone = (queue: QueueDto) => here().get(queue.queueId) === total();
  const badge = (queue: QueueDto): string | undefined => {
    const count = here().get(queue.queueId);
    if (count === undefined) return undefined;
    return everyone(queue) ? t("appQueueCurrent") : t("appQueueAlreadyHere", { n: count });
  };

  return (
    <Sheet
      {...props.sheet}
      dismissible={moving() === null}
      title={t("moveToQueueAction")}
      description={total() > 1 ? t("nTasks", { n: total() }) : undefined}
      footer={
        creating() ? (
          <Button block label={t("appQueueCreateAndMove")} busy={moving() === ""} disabled={host.data.readonly()} onPress={() => void createAndMove()} />
        ) : undefined
      }
    >
      <If when={total() > 0} else={<Text tone="muted">{t("appQueueMoveGone")}</Text>}>
        <If when={failed()}>
          {(failure) => (
            <Banner
              tone="error"
              title={t("appQueueMoveFailed", { n: failure().result.failed.length })}
              message={reasonOf(failure().result.error, failure().host)}
              actions={[{ label: t("mobileRetry"), icon: "refresh-cw", onPress: () => void move(failure().result.failed, failure().queueId) }]}
            />
          )}
        </If>
        <Section footer={t("detailQueueMoveHint")}>
          <Each of={queues()} key={(queue) => queue.queueId}>
            {(queue) => (
              <Row
                title={labelOf(queue())}
                description={summaryOf(queue(), undefined)}
                trailing={<If when={badge(queue())}>{(label) => <Badge label={label()} tone="primary" />}</If>}
                accessory="none"
                busy={moving() === queue().queueId}
                readOnly={host.data.readonly() || moving() !== null || everyone(queue())}
                onPress={() => void move(taskIds, queue().queueId)}
                testID={`move-to-${queue().queueId}`}
              />
            )}
          </Each>
          <If when={!creating()}>
            <Row
              title={t("createQueueAction")}
              icon="plus"
              tone="primary"
              accessory="none"
              readOnly={host.data.readonly() || moving() !== null}
              onPress={() => creating.set(true)}
              testID="move-create"
            />
          </If>
        </Section>
        <If when={creating()}>
          <Field
            label={t("queueNameLabel")}
            placeholder={t("queueNameHint")}
            value={name()}
            onChange={(value) => {
              name.set(value);
              nameError.set(null);
            }}
            error={nameError()}
            autoFocus
            returnKey="done"
            onSubmit={() => void createAndMove()}
            testID="move-new-name"
          />
        </If>
      </If>
    </Sheet>
  );
}
