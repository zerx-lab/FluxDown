// 种子里的单个文件：优先级与重命名。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { fmt, t, translate } from "../../../i18n";
import { PRIORITY_LEVELS, priorityLabelKey, priorityLevel, renameTarget, splitFilePath } from "../../../shared/downloads";
import type { BtFilesDto, BtTaskFileDto } from "../../../shared/protocol";
import { router, type SheetControl, type Sheets, usePageHost, useUnsaved } from "../../../shell";
import { session } from "../../../store";
import { Button, Field, Row, Section, Sheet } from "../../../ui";
import { submit } from "../../task/edit";
import { useSaving } from "../../task/editing";
import { fileRenames, percent, setPriority } from "./files";
import type { Poll } from "./poll";

export function FileSheet(props: {
  open: boolean;
  onClose: () => void;
  file: BtTaskFileDto | undefined;
  taskId: string;
  poll: Poll<BtFilesDto>;
}): JSX.Element {
  let renaming = false;
  /** 两个面板不叠在一起：等这一个退场，再打开改名的。 */
  const exited = () => {
    const file = props.file;
    if (renaming && file !== undefined) {
      router.present({ name: "btRenameFile", taskId: props.taskId, index: file.index, path: file.path });
    }
    renaming = false;
  };
  return (
    <Sheet
      open={props.open}
      onClose={() => props.onClose()}
      onExited={exited}
      title={props.file === undefined ? t("btTabFiles") : splitFilePath(props.file.path).name}
      description={
        props.file === undefined ? undefined : `${fmt.bytes(props.file.size)} · ${percent(props.file.downloaded, props.file.size)}`
      }
      testID="bt-file-sheet"
    >
      <If when={props.file}>
        {(file) => (
          <View class="gap-6">
            <Section title={t("btFileColumnPriority")}>
              <Each of={PRIORITY_LEVELS} key={(level) => level}>
                {(level) => (
                  <Row
                    title={translate(priorityLabelKey(level()))}
                    accessory={priorityLevel(file().priority) === level() ? "check" : "none"}
                    readOnly={session.readonly()}
                    selected={priorityLevel(file().priority) === level()}
                    onPress={() => {
                      void setPriority(props.poll, props.taskId, new Set([file().index]), level());
                      props.onClose();
                    }}
                  />
                )}
              </Each>
            </Section>
            <Section>
              <Row
                title={t("btFileRename")}
                description={file().path}
                icon="pencil"
                accessory="none"
                readOnly={session.readonly()}
                onPress={() => {
                  renaming = true;
                  props.onClose();
                }}
              />
            </Section>
          </View>
        )}
      </If>
    </Sheet>
  );
}

export function RenameFileSheet(props: { params: Sheets["btRenameFile"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const { taskId, index, path } = untracked(() => props.params);
  const draft = signal(path);
  const target = () => renameTarget(draft(), path);
  const saving = useSaving({ taskId: () => taskId, what: "btFileRenameTitle", open: () => props.sheet.open });
  useUnsaved(
    () => !saving.busy() && target().kind !== "unchanged",
    () => t("btFileRenameTitle"),
  );

  const rename = async () => {
    const next = untracked(target);
    if (next.kind === "invalid") return;
    if (next.kind === "rename") {
      const send = () => submit(host, () => host.rpc.daemon.task.renameBtFile({ taskId, index, path: next.path }));
      if (!(await saving.run(send))) return;
      fileRenames.update((n) => n + 1);
    }
    props.sheet.onClose();
  };

  return (
    <Sheet
      {...props.sheet}
      title={t("btFileRenameTitle")}
      testID="bt-rename-sheet"
      footer={
        <Button
          block
          label={t("renameTask")}
          busy={saving.busy()}
          disabled={target().kind === "invalid" || host.data.readonly()}
          onPress={() => void rename()}
          testID="bt-rename-save"
        />
      }
    >
      <Field
        label={t("colFileName")}
        hint={t("btFileRenameHint")}
        value={draft()}
        onChange={(value) => {
          draft.set(value);
          saving.clear();
        }}
        error={saving.failure()?.reason ?? null}
        autoFocus
        clearable
        returnKey="done"
        onSubmit={() => void rename()}
        testID="bt-rename-input"
      />
    </Sheet>
  );
}
