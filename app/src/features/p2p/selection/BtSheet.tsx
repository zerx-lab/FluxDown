// BT 文件选择面板：挑文件、改名称与保存位置、开始下载。
// 划走是稍后再选；「取消」放弃这个任务，连同已暂存的数据一起删除。
import type { JSX } from "nsh";
import { cleanup, signal, untracked, View } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import { btSelectionCanConfirm, btSelectionName, btSelectionSaveDir } from "../../../shared/files";
import { confirm, type SelectionRequest, type SheetControl, toast } from "../../../shell";
import { hosts, session, task } from "../../../store";
import { Button, Sheet, Skeleton } from "../../../ui";
import { answer, explainClosing, isSubmitted, submit } from "../../selection/answer";
import { AnswerBar } from "../../selection/parts";
import { DetailsPane } from "./DetailsPane";
import { FileList } from "./FileList";
import { BtPicker } from "./picker";

/** 文件多于这个数，先显示占位，面板出现后再建树。 */
const BUILD_AT_ONCE = 1000;

export function BtSheet(props: { requests: readonly SelectionRequest<"bt">[]; sheet: SheetControl }): JSX.Element {
  const request = props.requests[0]!;
  const sheet = explainClosing(props.sheet, () => props.requests);
  const { files, saveDir: savedDir = "" } = request.kind;
  const savedName = untracked(() => task(request.taskId)?.fileName) ?? "";

  const create = () => new BtPicker(files, request.defaultChoice.kind === "bt" ? request.defaultChoice.indices : []);
  const picker = signal<BtPicker | null>(files.length <= BUILD_AT_ONCE ? create() : null);
  if (untracked(picker) === null) {
    const timer = setTimeout(() => picker.set(create()), 0);
    cleanup(() => clearTimeout(timer));
  }

  const name = signal(savedName);
  const saveDir = signal(savedDir);
  const editing = signal(false);
  const error = signal<string | null>(null);
  const busy = () => isSubmitted(request.requestId);

  const start = async () => {
    const indices = picker()?.selectedIndices() ?? [];
    // 空数组在协议里表示全部文件。
    if (indices.length === 0) return;
    const newDir = btSelectionSaveDir(savedDir, saveDir());
    const newName = btSelectionName(savedName, name());
    error.set(null);
    const result = await answer([request], () => ({
      kind: "bt",
      indices,
      ...(newDir === undefined ? {} : { saveDir: newDir }),
      ...(newName === undefined ? {} : { customName: newName }),
    }));
    error.set(result.error);
  };

  const discard = async () => {
    const choice = await confirm({
      title: t("appBtDiscardTitle", { host: hosts.name(session.hostId()) }),
      message: t("appBtDiscardMessage"),
      actions: [{ id: "delete", label: t("deleteTask"), destructive: true }],
    });
    // 确认期间请求可能已在别处答复，那时任务正在下载，不能再删。
    if (choice === null || !props.sheet.open || session.readonly()) return;
    error.set(null);
    const result = await submit(
      [request],
      () => session.rpc.daemon.task.delete({ taskId: request.taskId, deleteFiles: true }),
      ["notFound"],
    );
    error.set(result.error);
    // 任务已在别处删除时，文件删没删这里不知道，不说。
    if (result.error === null && result.gone.length === 0) toast.show({ text: t("mobileTaskFileDeleted") });
  };

  const label = () => {
    const count = picker()?.selectedCount() ?? 0;
    if (count === 0) return t("btFileSelectTitle");
    return t("btFileSelectConfirm", { count, size: fmt.bytes(picker()!.selectedSize()) });
  };

  return (
    <Sheet
      open={sheet.open}
      onClose={({ reason }) => {
        if (editing() && reason === "back") editing.set(false);
        else sheet.onClose();
      }}
      onExited={sheet.onExited}
      size="full"
      scroll={false}
      padded={false}
      title={t(editing() ? "appBtDetails" : "btFileSelectTitle")}
      // 「名称与保存位置」那一页的目录标题里已经写了主机。
      description={!editing() && session.hostId() !== LOCAL_HOST_ID ? t("appBtHost", { host: hosts.name(session.hostId()) }) : undefined}
      leading={editing() ? { id: "bt-back", icon: "arrow-left", label: t("back"), onPress: () => editing.set(false) } : undefined}
      footer={
        editing() ? (
          <Button block label={t("appBtDetailsDone")} disabled={!btSelectionCanConfirm(savedDir, saveDir(), 1)} onPress={() => editing.set(false)} />
        ) : (
          <AnswerBar
            label={label()}
            busy={busy()}
            disabled={!btSelectionCanConfirm(savedDir, saveDir(), picker()?.selectedCount() ?? 0)}
            error={error()}
            onConfirm={() => void start()}
            deadline={request}
            countdown={(seconds) => t("selectionAutoDefaultIn", { seconds })}
            cancel={{ label: t("cancel"), hint: t("appBtDiscardMessage"), onPress: () => void discard() }}
          />
        )
      }
      testID="bt-sheet"
    >
      <View class="min-h-0 flex-1">
        <View class="min-h-0 flex-1" accessibilityElementsHidden={editing()}>
          <If when={picker()} else={<Loading />}>
            {(ready) => (
              <FileList
                picker={ready()}
                name={name().trim() || savedName}
                saveDir={saveDir().trim() || savedDir}
                disabled={busy() || session.readonly()}
                onEdit={() => editing.set(true)}
              />
            )}
          </If>
        </View>
        {/* 盖在列表上面，返回时滚动位置与筛选都还在。 */}
        <If when={editing()}>
          <View class="absolute inset-0 bg-raised">
            <DetailsPane
              name={name()}
              namePlaceholder={savedName}
              onName={(value) => name.set(value)}
              saveDir={saveDir()}
              onSaveDir={(value) => saveDir.set(value)}
            />
          </View>
        </If>
      </View>
    </Sheet>
  );
}

function Loading(): JSX.Element {
  return (
    <View class="gap-5 px-4 pt-3">
      <Each of={[0, 1, 2, 3, 4, 5]}>
        {() => (
          <View class="flex-row items-center gap-4">
            <Skeleton width={24} height={24} />
            <View class="flex-1 gap-2">
              <Skeleton width="80%" height={16} />
              <Skeleton width="25%" height={12} />
            </View>
          </View>
        )}
      </Each>
    </View>
  );
}
