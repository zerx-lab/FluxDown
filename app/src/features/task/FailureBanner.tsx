// 失败的任务：原因、能做什么与对应的按钮。「重试」是下方的主按钮，这里不重复；
// 换链接、改请求头、改线程数直接在横幅下面展开，不用去别的分段里找。
import type { JSX } from "nsh";
import { computed, signal, View } from "nsh";
import { t } from "../../i18n";
import { isReplaceableUrl, sourcePageUrl } from "../../shared/downloads";
import { TASK_STATUS, type TaskEditCapabilities } from "../../shared/protocol";
import { FolderSheet, openPage, pageIcon, router, taskAction, usePageHost } from "../../shell";
import { Banner, type ButtonAction, Card, type IconName } from "../../ui";
import type { EditKey } from "./editing";
import { LinkEditor, RequestEditor, ThreadsEditor } from "./editors";
import { explainFailure, type Fix, HOST_TEXT_HIDDEN } from "./failure";
import { copyText } from "./fields";
import { isOpenRecording } from "./rules";
import { useTaskScope } from "./scope";
import { useCard } from "./useCard";
import { useFolderChange } from "./useFolderChange";

export function FailureBanner(props: { taskId: string }): JSX.Element {
  const { data } = usePageHost();
  const message = computed(() => {
    const dto = data.task(props.taskId);
    return dto?.status === TASK_STATUS.error ? dto.errorMessage : null;
  });
  return <If when={message() !== null}><Explained taskId={props.taskId} message={message() ?? ""} /></If>;
}

function Explained(props: { taskId: string; message: string }): JSX.Element {
  const { data } = usePageHost();
  const { editable, slot } = useTaskScope();
  const card = useCard(
    () => props.taskId,
    () => props.message,
  );
  const failure = computed(() => explainFailure(props.message, card()));
  const folder = useFolderChange(() => props.taskId);
  const redownloading = signal(false);

  const locked = () => {
    const dto = data.task(props.taskId);
    return dto !== undefined && isOpenRecording(dto);
  };
  const supports = (capability: keyof TaskEditCapabilities) => !locked() && editable.snapshot()?.capabilities[capability] !== false;
  /** 就地编辑的按钮。属性还没取到时先不能点；取不到时不给，原因与重试在下面的分段里。 */
  const edit = (capability: keyof TaskEditCapabilities, key: EditKey, label: string, icon: IconName): ButtonAction | null => {
    const loading = editable.snapshot() === null;
    if (!supports(capability) || (loading && editable.failure() !== null)) return null;
    return { label, icon, disabled: data.readonly() || loading, onPress: () => slot.open(key, "banner") };
  };
  const buttons: Record<Fix, () => ButtonAction | null> = {
    link: () =>
      !locked() && isReplaceableUrl(data.task(props.taskId)?.url ?? "")
        ? { label: t("webChangeUrl"), icon: "link", disabled: data.readonly(), onPress: () => slot.open("link", "banner") }
        : null,
    request: () => edit("request", "request", t("appFailEditRequest"), "pencil"),
    threads: () => edit("segments", "threads", t("editThreads"), "gauge"),
    space: () => ({ label: t("appTaskFreeSpace"), icon: "hard-drive", onPress: () => router.present({ name: "freeSpace" }) }),
    folder: () =>
      supports("storage")
        ? {
            label: t("appFailChangeDir"),
            icon: "folder",
            busy: folder.busy(),
            disabled: data.readonly(),
            onPress: folder.open,
          }
        : null,
    redownload: () => {
      const dto = data.task(props.taskId);
      const action = taskAction("redownload");
      if (dto === undefined || action?.state([dto]) !== "ready") return null;
      const run = async () => {
        if (redownloading()) return;
        redownloading.set(true);
        await action.run([dto]);
        redownloading.set(false);
      };
      return {
        label: t("redownloadTask"),
        icon: "rotate-ccw",
        busy: redownloading(),
        disabled: data.readonly(),
        onPress: () => void run(),
      };
    },
    source: () => {
      const dto = data.task(props.taskId);
      const url = dto === undefined ? null : sourcePageUrl(dto);
      return url === null ? null : { label: t("detailOpenSourcePage"), icon: pageIcon(), onPress: () => void openPage(url) };
    },
  };
  const actions = (): readonly ButtonAction[] => {
    const fixes = failure().fixes.flatMap((fix) => buttons[fix]() ?? []);
    const raw = HOST_TEXT_HIDDEN ? failure().detail : null;
    return raw === null ? fixes : [...fixes, { label: t("appFailCopyRaw"), icon: "copy", onPress: () => void copyText(props.message) }];
  };
  const advice = () => [failure().advice, folder.error()].filter((text) => text !== null).join("\n");

  return (
    <View class="gap-3 self-stretch" testID="task-failure">
      <Banner
        tone={card() === "checking" ? "info" : "error"}
        title={failure().reason}
        message={advice() || undefined}
        detail={HOST_TEXT_HIDDEN ? undefined : (failure().detail ?? undefined)}
        actions={actions()}
      />
      <FolderSheet picker={folder.picker} />
      <If when={slot.shows("link", "banner")}>
        <Card>
          <LinkEditor taskId={props.taskId} />
        </Card>
      </If>
      <If when={slot.shows("request", "banner")}>
        <Card>
          <RequestEditor taskId={props.taskId} />
        </Card>
      </If>
      <If when={slot.shows("threads", "banner")}>
        <Card>
          <ThreadsEditor taskId={props.taskId} />
        </Card>
      </If>
    </View>
  );
}
