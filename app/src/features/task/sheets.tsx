// 任务的三个面板：重命名、限速、清理空间。前两个也从下载列表的菜单打开。
import type { JSX } from "nsh";
import { batch, computed, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, type MessageKey, t } from "../../i18n";
import { TASK_STATUS, type TaskDto } from "../../shared/protocol";
import { type PageHost, router, type SheetControl, usePageHost, useUnsaved } from "../../shell";
import { Button, EmptyState, Field, NumberField, SelectSheet, Sheet, type SheetCloseReason } from "../../ui";
import { type SaveFailure, saveLimit, submit } from "./edit";
import { useSaver, useSaving } from "./editing";
import { speedUnits } from "./fields";
import { automaticName, joinFileName, splitFileName } from "./names";
import { downloadLimitOf } from "./rules";

const RENAME_ERRORS: Readonly<Record<string, MessageKey>> = {
  "invalid-name": "renameErrInvalidName",
  "task-active": "renameErrTaskActive",
  "edit-busy": "appTaskEditBusy",
  "shared-source-file": "appTaskRenameShared",
  "target-exists": "renameErrTargetExists",
  "not-found": "renameErrNotFound",
};

/** 文件名与扩展名分开改；可以换回服务器或链接给出的名称。 */
export function RenameSheet(props: { params: { taskId: string }; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const { taskId } = untracked(() => props.params);
  const before = untracked(() => host.data.task(taskId));
  // 文件夹没有扩展名，名字里的点不拆。
  const split = (name: string) => (before?.isDirectory ? { stem: name, extension: "" } : splitFileName(name));
  const initial = split(before?.fileName ?? "");
  const stem = signal(initial.stem);
  const extension = signal(initial.extension);
  const saving = useSaving({ taskId: () => taskId, what: "colFileName", open: () => props.sheet.open });
  const restoring = signal(false);
  /** 服务器与链接都没有给出名称。 */
  const nameless = signal(false);
  const origin = signal<string | null>(null);
  const name = () => joinFileName({ stem: stem(), extension: extension() });
  const busy = () => saving.busy() || restoring();
  useUnsaved(
    () => !saving.busy() && name() !== joinFileName(initial),
    () => t("renameTaskTitle"),
  );
  const edited = (change: () => void) =>
    batch(() => {
      change();
      saving.clear();
      nameless.set(false);
      origin.set(null);
    });

  const rename = async () => {
    const fileName = untracked(name);
    if (untracked(busy) || fileName === "") return;
    const send = () => submit(host, () => host.rpc.daemon.task.rename({ taskId, fileName }), RENAME_ERRORS);
    if (fileName === before?.fileName || (await saving.run(send))) props.sheet.onClose();
  };

  const restore = async () => {
    if (untracked(busy)) return;
    const url = before?.url ?? "";
    restoring.set(true);
    let probed = "";
    try {
      probed = (await host.rpc.daemon.link.probe({ url })).fileName;
    } catch {
      // 服务器没有答复时改用链接里的名称，下面会写明来源。
    }
    const automatic = automaticName(url, probed);
    const parts = split(automatic);
    batch(() => {
      restoring.set(false);
      saving.clear();
      nameless.set(automatic === "");
      if (automatic === "") return;
      stem.set(parts.stem);
      extension.set(parts.extension);
      origin.set(t(probed === "" ? "appTaskAutoNameFromLink" : "appTaskAutoNameFromServer"));
    });
  };

  return (
    <Sheet
      {...props.sheet}
      title={t("renameTaskTitle")}
      testID="rename-sheet"
      footer={
        <Button
          block
          label={t("renameTask")}
          busy={saving.busy()}
          disabled={name() === "" || restoring() || host.data.readonly()}
          onPress={() => void rename()}
          testID="rename-save"
        />
      }
    >
      <Field
        label={t("colFileName")}
        autoFocus
        clearable
        value={stem()}
        onChange={(value) => edited(() => stem.set(value))}
        onSubmit={() => void rename()}
        hint={origin() ?? undefined}
        error={saving.failure()?.reason ?? (nameless() ? t("appTaskAutoNameNone") : null)}
        testID="rename-stem"
      />
      <If when={!before?.isDirectory}>
        <Field
          label={t("extensionsLabel")}
          kind="code"
          value={extension()}
          onChange={(value) => edited(() => extension.set(value))}
          onSubmit={() => void rename()}
          placeholder={t("appTaskNoExtension")}
          hint={extension().trim() === initial.extension ? undefined : t("appTaskExtensionHint")}
          testID="rename-extension"
        />
      </If>
      <View class="-ml-3 flex-row">
        <Button
          variant="ghost"
          size="sm"
          icon="rotate-ccw"
          label={t("appTaskAutoName")}
          busy={restoring()}
          disabled={saving.busy() || host.data.readonly()}
          onPress={() => void restore()}
          testID="rename-restore"
        />
      </View>
    </Sheet>
  );
}

export interface LimitPanelProps {
  sheet: SheetControl;
  taskId: string;
  title: MessageKey;
  /** 任务表里的这项限速（字节 / 秒），0 为不限。 */
  limitOf: (task: TaskDto) => number;
  /** `opened` 是打开面板时的限速，别处改过就以冲突返回；为 null 时不比较，直接覆盖。 */
  save: (host: PageHost, taskId: string, bytesPerSecond: number, opened: number | null) => Promise<SaveFailure | null>;
}

/** 改单个任务的一项限速；是哪一项、怎样保存由调用方给出。 */
export function LimitPanel(props: LimitPanelProps): JSX.Element {
  const host = usePageHost();
  const taskId = untracked(() => props.taskId);
  const title = untracked(() => props.title);
  const read = () => {
    const dto = host.data.peekTask(taskId);
    return dto === undefined ? 0 : props.limitOf(dto);
  };
  /** 打开面板时的限速，保存时据此发现别处的修改。 */
  const opened = signal(read());
  const value = signal<number | null>(untracked(opened) || null);
  const saver = useSaver({
    taskId: () => taskId,
    what: title,
    open: () => props.sheet.open,
    submit: (force) => props.save(host, taskId, untracked(value) ?? 0, force ? null : untracked(opened)),
    reset: () =>
      batch(() => {
        opened.set(read());
        value.set(untracked(opened) || null);
      }),
    done: () => props.sheet.onClose(),
  });
  useUnsaved(
    () => !saver.busy() && (value() ?? 0) !== opened(),
    () => t(title),
  );
  return (
    <Sheet
      {...props.sheet}
      title={t(title)}
      description={host.data.task(taskId)?.fileName}
      testID="limit-sheet"
      footer={
        <If
          when={saver.conflict()}
          else={
            <Button
              block
              label={value() ? t("appTaskLimitTo", { speed: `${fmt.bytes(value() ?? 0)}/s` }) : t("appTaskLimitNone")}
              busy={saver.busy()}
              disabled={host.data.readonly()}
              onPress={saver.save}
              testID="limit-save"
            />
          }
        >
          <View class="gap-2">
            <Button block label={t("appTaskUseMine")} disabled={host.data.readonly()} onPress={saver.useMine} testID="limit-mine" />
            <Button block variant="ghost" label={t("appTaskUseLatest")} onPress={saver.useLatest} testID="limit-latest" />
          </View>
        </If>
      }
    >
      <NumberField
        label={t(title)}
        hideLabel
        hint={t("appTaskLimitHint")}
        placeholder={t("appTaskNoLimit")}
        units={speedUnits()}
        min={0}
        autoFocus
        value={value()}
        onChange={(next) => value.set(next)}
        error={saver.error()}
        testID="limit-input"
      />
    </Sheet>
  );
}

/** 单个任务的下载限速。 */
export function LimitSheet(props: { params: { taskId: string }; sheet: SheetControl }): JSX.Element {
  return (
    <LimitPanel sheet={props.sheet} taskId={props.params.taskId} title="speedLimitTitle" limitOf={downloadLimitOf} save={saveLimit} />
  );
}

/** 只列最占地方的一批，足够腾出空间。 */
const LARGEST = 50;

/** 选出要删的已完成任务，再交给统一的删除确认。 */
export function FreeSpaceSheet(props: { sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const files = untracked(() => host.data.daemonField("tasks") ?? [])
    .filter((dto) => dto.status === TASK_STATUS.completed && !dto.fileMissing && dto.totalBytes > 0)
    .sort((left, right) => right.totalBytes - left.totalBytes)
    .slice(0, LARGEST);
  const chosen = signal<readonly string[]>([]);
  const freed = computed(() => {
    const picked = new Set(chosen());
    return files.reduce((sum, dto) => (picked.has(dto.taskId) ? sum + dto.totalBytes : sum), 0);
  });
  const close = ({ reason }: { reason: SheetCloseReason }) => {
    props.sheet.onClose();
    const taskIds = untracked(chosen);
    if (reason === "button" && taskIds.length > 0) router.present({ name: "deleteTasks", taskIds });
  };
  const where = () => t("appTaskFreeSpaceHint", { host: host.name() });
  if (files.length === 0) {
    return (
      <Sheet {...props.sheet} title={t("appTaskFreeSpace")}>
        <EmptyState icon="hard-drive" title={t("appTaskFreeSpaceNone")} message={t("appTaskFreeSpaceNoneHint")} />
      </Sheet>
    );
  }
  return (
    <SelectSheet
      {...props.sheet}
      onClose={close}
      title={t("appTaskFreeSpace")}
      description={where()}
      multiple
      options={files.map((dto) => ({ key: dto.taskId, label: dto.fileName, detail: fmt.bytes(dto.totalBytes) }))}
      selected={chosen()}
      onChange={(keys) => chosen.set(keys)}
      doneLabel={chosen().length === 0 ? t("appTaskFreeSpaceLater") : t("appTaskFreeSpaceDelete", { n: chosen().length, size: fmt.bytes(freed()) })}
      testID="free-space-sheet"
    />
  );
}
