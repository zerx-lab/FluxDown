// 只在这台手机上做的动作：打开、所在文件夹、分享、复制。不经过主机，重连期间也能用。
import { Haptics } from "nsh/mobile";
import { launch, LOCAL_HOST_ID, native } from "../../../bridge";
import { t } from "../../../i18n";
import type { TaskDto } from "../../../shared/protocol";
import { confirm, toast } from "../../../shell";
import { session } from "../../../store";
import { reportFailure } from "./outcome";
import { filePath, hasFile, linkOf } from "./rules";

/** 当前主机就是这台手机，文件可以直接打开。 */
export const onThisPhone = (): boolean => session.hostId() === LOCAL_HOST_ID;

/** iOS 的路径在应用沙盒里，别的应用用不了，重装后还会变。 */
export const pathIsUseful = (): boolean => !(onThisPhone() && launch.platform === "ios");

/** 可以交给别的应用的文件；文件夹没有对应的分享方式。 */
export const shareable = (task: TaskDto): boolean => hasFile(task) && !task.isDirectory;

/** 失败在这里提示，用户取消不提示；答复是否做成了。 */
async function succeeds(call: () => Promise<unknown>): Promise<boolean> {
  try {
    await call();
    return true;
  } catch (error) {
    reportFailure(error);
    return false;
  }
}

export const openTask = (task: TaskDto): Promise<boolean> =>
  succeeds(() => native.files.open({ path: filePath(task) }));

/** 文件还没下载完或已经移走时，显示它的保存位置。 */
export const openFolder = (task: TaskDto): Promise<boolean> =>
  succeeds(() => native.files.openFolder({ path: hasFile(task) ? filePath(task) : task.saveDir }));

/** 有不能分享的先说明数量；一起分享的文件交给同一个系统面板。全部都分享了才答复 `true`。 */
export async function shareFiles(tasks: readonly TaskDto[]): Promise<boolean> {
  const files = tasks.filter(shareable);
  if (files.length === 0) return false;
  if (files.length < tasks.length) {
    const choice = await confirm({
      title: t("appShareSomeTitle", { n: files.length }),
      message: t("appShareSomeMessage", { n: tasks.length - files.length }),
      actions: [{ id: "share", label: t("appShareFile") }],
    });
    if (choice === null) return false;
  }
  const shared = await succeeds(() => native.files.share({ paths: files.map(filePath) }));
  return shared && files.length === tasks.length;
}

const lines = (tasks: readonly TaskDto[], read: (task: TaskDto) => string): string[] =>
  tasks.map(read).filter((line) => line !== "");

export async function shareLinks(tasks: readonly TaskDto[]): Promise<boolean> {
  const links = lines(tasks, linkOf);
  const shared = await succeeds(() => native.files.share({ text: links.join("\n") }));
  return shared && links.length === tasks.length;
}

export async function copyText(text: string, done: string): Promise<boolean> {
  if (!(await succeeds(() => native.clipboard.write({ text })))) return false;
  Haptics.selection();
  toast.show({ text: done });
  return true;
}

/** 每行一个，复制后说明复制了什么。全部都有可复制的内容才答复 `true`。 */
async function copy(
  tasks: readonly TaskDto[],
  read: (task: TaskDto) => string,
  done: (n: number) => string,
): Promise<boolean> {
  const copied = lines(tasks, read);
  return (await copyText(copied.join("\n"), done(copied.length))) && copied.length === tasks.length;
}

export const copyLinks = (tasks: readonly TaskDto[]): Promise<boolean> =>
  copy(tasks, linkOf, (n) => (n === 1 ? t("appCopiedLink") : t("appCopiedLinks", { n })));

export const copyNames = (tasks: readonly TaskDto[]): Promise<boolean> =>
  copy(
    tasks,
    (task) => task.fileName,
    (n) => (n === 1 ? t("appCopiedName") : t("appCopiedNames", { n })),
  );

export const copyPaths = (tasks: readonly TaskDto[]): Promise<boolean> =>
  copy(tasks, filePath, (n) => (n === 1 ? t("mobilePathCopied") : t("appCopiedPaths", { n })));
