// 删除任务组的确认：始终询问，写明在哪台主机上、有多少个任务。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../i18n";
import { type SheetControl, usePageHost } from "../../shell";
import { ConfirmPanel } from "../../ui";
import { attempt } from "./actions";
import { deleteGroup } from "./leave";

declare module "../../shell/routes" {
  interface Sheets {
    deleteGroup: { groupId: string };
  }
}

export function DeleteGroupSheet(props: { params: { groupId: string }; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const working = signal<"keep" | "files" | null>(null);
  // 删除成功后组就不在了，退场期间仍要显示原来的内容。
  const groupId = props.params.groupId;
  const name = host.data.daemonField("groups")?.find((group) => group.groupId === groupId)?.name || groupId;
  const count = host.data.groupTaskIds(groupId).length;
  const hostName = untracked(host.name);

  const remove = async (kind: "keep" | "files") => {
    working.set(kind);
    const removed = await attempt(() => deleteGroup(host, groupId, kind === "files"), hostName);
    working.set(null);
    if (removed) props.sheet.onClose();
  };

  return (
    <ConfirmPanel
      {...props.sheet}
      title={t("appGroupDeleteTitle", { name })}
      message={t("appGroupDeleteScope", { host: hostName, n: count })}
      actions={[
        {
          id: "keep",
          label: t("appGroupDeleteKeep"),
          detail: t("appGroupDeleteKeepDetail"),
          icon: "list",
          busy: working() === "keep",
          disabled: host.data.readonly(),
          onPress: () => void remove("keep"),
        },
        {
          id: "files",
          label: t("deleteTaskAndFile"),
          detail: t("appGroupDeleteFilesDetail", { host: hostName }),
          icon: "trash-2",
          destructive: true,
          busy: working() === "files",
          disabled: host.data.readonly(),
          onPress: () => void remove("files"),
        },
      ]}
    />
  );
}
