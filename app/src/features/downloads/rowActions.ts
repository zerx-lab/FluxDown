// 列表行上的动作：右侧按钮、滑动、长按菜单。三处来自同一份定义，滑动能做的菜单里一定有。
// 当前主机的任务取自任务动作登记表；下发到其他设备的任务与任务组不在登记表里，在这里给出。
import { t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import { copyableShareUrl, remoteCan } from "../../shared/downloads";
import type { TaskDto } from "../../shared/protocol";
import { router, taskAction, type TaskActionEntry, taskActions, taskMenu, taskSwipe, toast } from "../../shell";
import { daemonField, type GroupSummary, session } from "../../store";
import type { ActionEntry, IconName } from "../../ui";
import { receivers } from "../remote/device";
import {
  askToDelete,
  copyText,
  pauseGroup,
  pauseTasks,
  resumeGroup,
  resumeTasks,
  retryGroup,
} from "./actions";
import type { Picked } from "./picks";

export interface RowButton {
  id: string;
  label: string;
  icon: IconName;
  destructive?: boolean;
  /** 不能用的原因。 */
  reason: string | null;
  /** 答复 `true` = 对全部目标生效，见 `TaskActionEntry.run`。 */
  run: () => Promise<boolean>;
}

export interface RowActions {
  /** 右侧按钮；没有合适的动作时为 `null`，显示进入详情的箭头。 */
  main: RowButton | null;
  /** 右滑：暂停或继续，或别的域登记的同类动作。 */
  toggle: RowButton | null;
  /** 左滑露出的删除按钮上的文字；设置为免确认时直接写明后果。 */
  removeLabel: string;
  /** 点按按钮按设置执行；滑到底容易误触，始终先询问。 */
  remove: (by: "press" | "swipe") => void;
  menu: () => ActionEntry[];
}

const offline = (): string | null => (session.readonly() ? t("appActionOffline") : null);

function fromEntry(entry: TaskActionEntry | undefined, tasks: readonly TaskDto[]): RowButton | null {
  const state = entry?.state(tasks) ?? "hidden";
  if (entry === undefined || state === "hidden") return null;
  return {
    id: entry.id,
    label: entry.label(tasks),
    icon: entry.icon(tasks),
    destructive: entry.destructive,
    reason: state === "ready" ? null : state.reason,
    run: () => entry.run(tasks),
  };
}

/** 只打开页面或面板的按钮：按下时还没有改动任何任务。 */
const opening = (open: () => void) => (): Promise<boolean> => {
  open();
  return Promise.resolve(false);
};

/** 滑动时没有地方写不能用的原因，执行后再提示。 */
function explained(button: RowButton | null): RowButton | null {
  if (button === null || button.reason === null) return button;
  const { reason } = button;
  return { ...button, run: opening(() => toast.show({ text: reason })) };
}

const toMenu = ({ id, label, icon, destructive, reason, run }: RowButton): ActionEntry => ({
  id,
  label,
  icon,
  destructive,
  ...(reason === null ? {} : { disabled: true, detail: reason }),
  onSelect: () => void run(),
});

/** 分段拼成菜单，空的段不留分隔。 */
const sections = (...groups: readonly (readonly (RowButton | null)[])[]): ActionEntry[] =>
  groups
    .map((group) => group.filter((button) => button !== null).map(toMenu))
    .filter((group) => group.length > 0)
    .flatMap((group, index) => (index === 0 ? group : ["divider" as const, ...group]));

// —— 当前主机上的任务 ——

export function taskRowActions(task: TaskDto): RowActions {
  const tasks = [task];
  const remove = taskAction("delete");
  return {
    main: fromEntry(taskAction("main"), tasks),
    toggle: explained(fromEntry(taskSwipe(tasks), tasks)),
    removeLabel: remove?.label(tasks) ?? t("delete"),
    remove: (by) => (by === "press" ? void remove?.run(tasks) : askToDelete(tasks)),
    menu: () => taskMenu("list", tasks),
  };
}

// —— 下发到其他设备的任务 ——

/** 那台设备的页面：远程任务的进度与失败原因都在那里。 */
export const openDevice = (view: DownloadTaskView): void =>
  router.open({ name: "device", target: `cloud:${view.toDevice}` });

const removeButton = (ask: () => void): RowButton => ({
  id: "delete",
  label: t("delete"),
  icon: "trash-2",
  destructive: true,
  reason: offline(),
  run: opening(ask),
});

export function remoteRowActions(view: DownloadTaskView): RowActions {
  const toggle = ((): RowButton | null => {
    const pause = remoteCan(view, "pause");
    if (!pause && !remoteCan(view, "resume")) return null;
    const reason = offline() ?? receivers(session.current().data)(view.toDevice).reason;
    return pause
      ? { id: "pause", label: t("pause"), icon: "pause", reason, run: () => pauseTasks([], [view]) }
      : { id: "resume", label: t("resume"), icon: "play", reason, run: () => resumeTasks([], [view]) };
  })();
  const remove = () => askToDelete([], [view]);
  const link = copyableShareUrl(view);
  return {
    main: toggle,
    toggle: explained(toggle),
    removeLabel: t("delete"),
    remove,
    menu: () =>
      sections(
        [
          { id: "device", label: t("appOpenDevice"), icon: "monitor-smartphone", reason: null, run: opening(() => openDevice(view)) },
          link === ""
            ? null
            : {
                id: "copyLink",
                label: t("detailActionCopyLink"),
                icon: "copy",
                reason: null,
                run: () => copyText(link, t("appCopiedLink")),
              },
        ],
        [toggle],
        [removeButton(remove)],
      ),
  };
}

// —— 任务组 ——

export function groupRowActions(groupId: string, summary: GroupSummary): RowActions {
  const reason = offline();
  const toggle = ((): RowButton | null => {
    if (summary.downloading + summary.pending > 0) {
      return { id: "pause", label: t("pause"), icon: "pause", reason, run: () => pauseGroup(groupId) };
    }
    if (summary.paused > 0) return { id: "resume", label: t("resume"), icon: "play", reason, run: () => resumeGroup(groupId) };
    return null;
  })();
  const retry: RowButton | null =
    summary.failed === 0
      ? null
      : { id: "retry", label: t("mobileRetry"), icon: "rotate-cw", reason, run: () => retryGroup(groupId) };
  const remove = () => router.present({ name: "deleteGroup", groupId });
  const source = daemonField("groups")?.find((group) => group.groupId === groupId)?.sourceUrl ?? "";
  return {
    main: toggle ?? retry,
    toggle: toggle ?? retry,
    removeLabel: t("delete"),
    remove,
    menu: () =>
      sections(
        [
          {
            id: "open",
            label: t("appOpenGroup"),
            icon: "folder-open",
            reason: null,
            run: opening(() => router.open({ name: "group", groupId })),
          },
          source === ""
            ? null
            : {
                id: "copyLink",
                label: t("detailActionCopyLink"),
                icon: "copy",
                reason: null,
                run: () => copyText(source, t("appCopiedLink")),
              },
        ],
        [toggle, retry],
        [removeButton(remove)],
      ),
  };
}

// —— 多选 ——

/**
 * 操作条上的按钮。选中了其他设备上的任务时，只给两边都能做的动作。
 * 只有图标的按钮写不出后果，删除一律先问，文字也不写成直接删除。
 */
export function pickedButtons({ tasks, remote }: Picked): RowButton[] {
  if (tasks.length + remote.length === 0) return [];
  const remove = removeButton(() => askToDelete(tasks, remote));
  if (remote.length === 0) {
    return taskActions("selection", "bar", tasks)
      .map((entry) => (entry.id === remove.id ? remove : fromEntry(entry, tasks)))
      .filter((button) => button !== null);
  }
  const receiver = receivers(session.current().data);
  // 有一个能做就可用；做不到的那部分在执行后说明。
  const both = (action: "resume" | "pause"): Pick<RowButton, "id" | "reason"> | null => {
    const reasons = new Set<string | null>();
    for (const view of remote) if (remoteCan(view, action)) reasons.add(offline() ?? receiver(view.toDevice).reason);
    const state = taskAction(action)?.state(tasks) ?? "hidden";
    if (state !== "hidden") reasons.add(state === "ready" ? null : state.reason);
    const [first] = reasons;
    return first === undefined ? null : { id: action, reason: reasons.has(null) ? null : first };
  };
  const resume = both("resume");
  const pause = both("pause");
  return [
    ...(resume === null
      ? []
      : [{ ...resume, label: t("resume"), icon: "play" as const, run: () => resumeTasks(tasks, remote) }]),
    ...(pause === null
      ? []
      : [{ ...pause, label: t("pause"), icon: "pause" as const, run: () => pauseTasks(tasks, remote) }]),
    remove,
  ];
}

export const pickedMenu = ({ tasks, remote }: Picked): ActionEntry[] =>
  remote.length > 0 || tasks.length === 0 ? [] : taskMenu("selection", tasks);
