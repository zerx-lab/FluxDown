// 新建队列，或给自定义队列改名。新建后直接进入它的设置。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { router, type SheetControl, type Sheets, toast } from "../../shell";
import { daemonField, session } from "../../store";
import { Button, Field, Sheet } from "../../ui";
import { createFailureText, createQueue, nameProblem } from "./actions";
import { createQueueEditor } from "./editor";
import { hostName } from "./text";

export function QueueNameSheet(props: { params: Sheets["queueName"]; sheet: SheetControl }): JSX.Element {
  const { queueId } = untracked(() => props.params);
  const original = untracked(() => daemonField("queues")?.find((queue) => queue.queueId === queueId)?.name ?? "");
  const hostId = untracked(() => session.hostId());
  const editor = queueId === undefined ? null : createQueueEditor(queueId, hostId);
  const name = signal(original);
  const error = signal<string | null>(null);
  const busy = signal(false);

  const submit = async () => {
    if (busy()) return;
    const wanted = name().trim();
    const problem = nameProblem(wanted, queueId);
    error.set(problem);
    if (problem !== null) return;
    if (editor !== null && wanted === original) {
      props.sheet.onClose();
      return;
    }
    busy.set(true);
    const host = hostName();
    try {
      if (editor === null) {
        const created = await createQueue(wanted);
        const here = untracked(() => props.sheet.open && session.hostId() === hostId);
        props.sheet.onClose();
        // 期间被通知等带到别处时不跳页。
        if (here) router.push({ name: "queue", queueId: created });
        else toast.show({ tone: "success", text: t("appQueueCreated", { name: wanted }) });
      } else if (await editor.save({ name: wanted })) {
        props.sheet.onClose();
      } else {
        error.set(untracked(() => editor.error("name")) ?? t("appQueueGone"));
      }
    } catch (failure) {
      Haptics.notification("error");
      const reason = createFailureText(failure, host);
      error.set(reason);
      if (!untracked(() => props.sheet.open)) toast.show({ tone: "error", text: reason });
    } finally {
      busy.set(false);
    }
  };

  return (
    <Sheet
      {...props.sheet}
      dismissible={!busy()}
      title={editor === null ? t("createQueueAction") : t("renameTask")}
      footer={
        <Button
          block
          label={editor === null ? t("createQueueAction") : t("queueSaveAction")}
          busy={busy()}
          disabled={session.readonly()}
          onPress={() => void submit()}
        />
      }
    >
      <Field
        label={t("queueNameLabel")}
        placeholder={t("queueNameHint")}
        value={name()}
        onChange={(value) => {
          name.set(value);
          error.set(null);
        }}
        error={error()}
        autoFocus
        returnKey="done"
        onSubmit={() => void submit()}
        testID="queue-name"
      />
    </Sheet>
  );
}
