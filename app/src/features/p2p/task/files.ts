// 种子文件表的数据与动作；规则来自 shared。
import { signal } from "nsh";
import { LOCAL_HOST_ID, native } from "../../../bridge";
import { t } from "../../../i18n";
import {
  applyChanges,
  BT_FILES_POLL_MS,
  leavesNothingToDownload,
  type PriorityLevel,
  priorityChanges,
  priorityLevel,
  progressFraction,
  progressPercentText,
} from "../../../shared/downloads";
import { type BtFilesDto, type BtTaskFileDto, TASK_STATUS, type TaskDto } from "../../../shared/protocol";
import { reasonOf, taskAction, toast } from "../../../shell";
import { hosts, session } from "../../../store";
import { attempt } from "../../group/actions";
import { sameFiles } from "./fileIndex";
import { type Poll, usePoll } from "./poll";

/** 改名成功的次数。改名在面板里进行，列表据此立即重新取，不等下一轮。 */
export const fileRenames = signal(0);

export const useFiles = (taskId: () => string): Poll<BtFilesDto> =>
  usePoll(
    () => {
      fileRenames();
      return taskId();
    },
    (id) => session.rpc.daemon.task.btFiles({ taskId: id }),
    BT_FILES_POLL_MS,
    sameFiles,
  );

export const wanted = (file: BtTaskFileDto): boolean => priorityLevel(file.priority) !== "skip";

export interface Refusal {
  text: string;
  tone: "warning" | "error";
}

/** 改一批文件的优先级。没有改成时返回原因，由调用处决定写在哪里。 */
export async function changePriority(
  poll: Poll<BtFilesDto>,
  taskId: string,
  targets: ReadonlySet<number>,
  level: PriorityLevel,
): Promise<Refusal | null> {
  const files = poll.data()?.files ?? [];
  const priorities = priorityChanges(files, targets, level);
  if (priorities.length === 0) return null;
  if (leavesNothingToDownload(files, priorities)) return { text: t("btFilesKeepOne"), tone: "warning" };
  const host = hosts.name(session.hostId());
  try {
    await poll.mutate(
      (data) => ({ ...data, files: applyChanges(data.files, priorities) }),
      () => session.rpc.daemon.task.setFilePriorities({ taskId, priorities }),
    );
    return null;
  } catch (error) {
    return { text: reasonOf(error, host), tone: "error" };
  }
}

/** 同 `changePriority`，原因用提示条说明。 */
export async function setPriority(
  poll: Poll<BtFilesDto>,
  taskId: string,
  targets: ReadonlySet<number>,
  level: PriorityLevel,
): Promise<void> {
  const refused = await changePriority(poll, taskId, targets, level);
  if (refused !== null) toast.show(refused);
}

export const percent = (downloaded: number, size: number): string => progressPercentText(progressFraction(downloaded, size));

/** 现在不能在这部手机上打开和分享文件的原因；可以时为 null。 */
export function fileBlock(task: Pick<TaskDto, "status" | "fileMissing">): string | null {
  const hostId = session.hostId();
  if (hostId !== LOCAL_HOST_ID) return t("appPeerFilesRemote", { host: hosts.name(hostId) });
  if (task.status !== TASK_STATUS.completed) return t("appPeerFilesUnfinished");
  return task.fileMissing ? t("appPeerFilesMissing") : null;
}

interface FilePlace {
  path: string;
  /** 主机给同名文件编第一个号时的路径，它存在就说明 `path` 可能是别的文件；名字确定时为 null。 */
  numbered: string | null;
}

/**
 * 下载完的文件在哪里，与主机的落盘规则一致（engine `compute_completion_layout`）：有任务目录时在目录里；
 * 没有时直接放在保存目录，遇到同名文件会编号。编号后的名字只有第一个文件的知道，就是任务的文件名。
 */
export function placeOfFile(
  task: Pick<TaskDto, "saveDir" | "fileName" | "isDirectory">,
  files: readonly BtTaskFileDto[],
  file: BtTaskFileDto,
): FilePlace {
  const root = task.saveDir.replace(/\/+$/, "");
  if (task.isDirectory) return { path: `${root}/${task.fileName}/${file.path}`, numbered: null };
  if (files.find(wanted)?.index === file.index) return { path: `${root}/${task.fileName}`, numbered: null };
  const dot = file.path.lastIndexOf(".");
  const stem = file.path.slice(0, dot > 0 ? dot : undefined);
  return { path: `${root}/${file.path}`, numbered: `${root}/${stem} (1)${file.path.slice(stem.length)}` };
}

type FileAction = (task: TaskDto, files: readonly BtTaskFileDto[], file: BtTaskFileDto) => Promise<boolean>;

/** 分不清哪个文件属于这个任务时不替用户猜，让他到文件夹里看。 */
const onFile =
  (run: (path: string) => Promise<unknown>): FileAction =>
  (task, files, file) =>
    attempt(async () => {
      const { path, numbered } = placeOfFile(task, files, file);
      const twin = numbered === null ? null : await native.files.canOpen({ path: numbered });
      if (twin === null || !(twin.file || twin.folder)) return run(path);
      const folder = taskAction("folder");
      return toast.show({
        text: t("appPeerFileTwin"),
        tone: "warning",
        action: folder && { label: folder.label([task]), onPress: () => void folder.run([task]) },
      });
    });

export const openFile = onFile((path) => native.files.open({ path }));

export const shareFile = onFile((path) => native.files.share({ paths: [path] }));
