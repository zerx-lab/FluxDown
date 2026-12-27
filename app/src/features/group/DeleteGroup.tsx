// 删除任务组的确认：始终询问，写明在哪台主机上、有多少个任务。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { t } from "../../i18n";
import type { SheetControl } from "../../shell";
import { daemonField, groupTaskIds, hosts, session } from "../../store";
import { ConfirmPanel } from "../../ui";
import { attempt } from "./actions";
import { deleteGroup } from "./leave";

declare module "../../shell/routes" {
  interface Sheets {
    deleteGroup: { groupId: string };
  }
}

export function DeleteGroupSheet(props: { params: { groupId: string }; sheet: SheetControl }): JSX.Element {
  const working = signal<"keep" | "files" | null>(null);
  // 删除成功后组就不在了，退场期间仍要显示原来的内容。
  const groupId = props.params.groupId;
  const name = daemonField("groups")?.find((group) => group.groupId === groupId)?.name || groupId;
  const count = groupTaskIds(groupId).length;
  const host = hosts.name(session.hostId());

  const remove = async (kind: "keep" | "files") => {
    working.set(kind);
    const removed = await attempt(() => deleteGroup(groupId, kind === "files"));
    working.set(null);
    if (removed) props.sheet.onClose();
  };

  return (
    <ConfirmPanel
      {...props.sheet}
      title={t("appGroupDeleteTitle", { name })}
      message={t("appGroupDeleteScope", { host, n: count })}
      actions={[
        {
          id: "keep",
          label: t("appGroupDeleteKeep"),
          detail: t("appGroupDeleteKeepDetail"),
          icon: "list",
          busy: working() === "keep",
          disabled: session.readonly(),
          onPress: () => void remove("keep"),
        },
        {
          id: "files",
          label: t("deleteTaskAndFile"),
          detail: t("appGroupDeleteFilesDetail", { host }),
          icon: "trash-2",
          destructive: true,
          busy: working() === "files",
          disabled: session.readonly(),
          onPress: () => void remove("files"),
        },
      ]}
    />
  );
}
