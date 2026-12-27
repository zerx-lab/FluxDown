// 种子任务自己的限速。下载与其他任务用同一个面板，上传只有种子有。
import type { JSX } from "nsh";
import { fmt, t } from "../../../i18n";
import type { TaskDto } from "../../../shared/protocol";
import { type PageHost, router, type SheetControl, type Sheets } from "../../../shell";
import { session, task } from "../../../store";
import { Row } from "../../../ui";
import { EditConflict, type SaveFailure, submit } from "../../task/edit";
import { downloadLimitOf } from "../../task/rules";
import { LimitPanel } from "../../task/sheets";

/** 字节 / 秒；0 与负值（沿用全局的哨兵）都表示这个任务自己不限速。 */
const uploadLimitOf = (owner: TaskDto): number => Math.max(0, owner.seedUploadLimitBps);

export function SpeedLimitRow(props: { taskId: string; kind: "download" | "upload" }): JSX.Element {
  const limit = () => {
    const owner = task(props.taskId);
    if (owner === undefined) return 0;
    return props.kind === "download" ? downloadLimitOf(owner) : uploadLimitOf(owner);
  };
  return (
    <Row
      title={t(props.kind === "download" ? "btTaskLimitDownload" : "btTaskLimitUpload")}
      value={limit() > 0 ? `${fmt.bytes(limit())}/s` : t("btSeedLimitsModeUnlimited")}
      accessory="menu"
      readOnly={session.readonly()}
      onPress={() => router.present({ name: props.kind === "download" ? "taskLimit" : "btUploadLimit", taskId: props.taskId })}
    />
  );
}

const saveUploadLimit = (
  host: PageHost,
  taskId: string,
  bytesPerSecond: number,
  opened: number | null,
): Promise<SaveFailure | null> =>
  submit(host, async () => {
    const owner = host.data.peekTask(taskId);
    if (opened !== null && owner !== undefined && uploadLimitOf(owner) !== opened) throw new EditConflict(null);
    await host.rpc.daemon.task.setBtLimits({ taskId, uploadLimitBps: bytesPerSecond });
  });

export function UploadLimitSheet(props: { params: Sheets["btUploadLimit"]; sheet: SheetControl }): JSX.Element {
  return (
    <LimitPanel
      sheet={props.sheet}
      taskId={props.params.taskId}
      title="btTaskLimitUpload"
      limitOf={uploadLimitOf}
      save={saveUploadLimit}
    />
  );
}
