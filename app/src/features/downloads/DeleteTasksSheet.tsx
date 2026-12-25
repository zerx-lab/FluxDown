// 删除确认（DESIGN §4.4）：写明删几个、在哪台机器上，文件是否一起删除。
import type { JSX } from "nsh";
import { computed, fontScale, signal, untracked, View, windowSize } from "nsh";
import { Haptics } from "nsh/mobile";
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import { remoteKey } from "../../shared/downloads";
import { type PageHost, type SheetControl, usePageHost } from "../../shell";
import { downloads } from "../../store";
import { ConfirmPanel, Text } from "../../ui";
import { receivers } from "../remote/device";
import { removalOf, removalText, takesFiles } from "../remote/removal";
import { nameOrLink } from "../task/name";
import { deleteTasks, report, stateOf, tally } from "./actions";

/** 面板的最大宽度，以及标题两侧的边距与关闭按钮。 */
const SHEET_WIDTH = 640;
const TITLE_INSET = 72;
const TITLE_SIZE = 20;
/** 标题最多三行；按词换行会空出一截，按两行半算。 */
const TITLE_LINES = 2.5;

/** 估计的宽度，以字号为单位。 */
function widthOf(char: string): number {
  if (char >= "\u1100") return 1;
  return /[A-Z0-9mw@%&]/.test(char) ? 0.75 : 0.6;
}

const widthOfAll = (text: string): number => [...text].reduce((sum, char) => sum + widthOf(char), 0);

/** 从头取到放不下为止。 */
function take(chars: readonly string[], room: number): string[] {
  let used = 0;
  const end = chars.findIndex((char) => (used += widthOf(char)) > room);
  return end === -1 ? [...chars] : chars.slice(0, end);
}

/** 写着文件名的标题。太长时省略名称中段，保留扩展名，不把下面的做法挤出屏幕。 */
function titleFor(name: string): string {
  const line = (Math.min(windowSize().width, SHEET_WIDTH) - TITLE_INSET) / (TITLE_SIZE * fontScale());
  const room = line * TITLE_LINES - widthOfAll(t("appGroupDeleteTitle", { name: "" }));
  if (widthOfAll(name) <= room) return t("appGroupDeleteTitle", { name });
  const chars = [...name];
  const tail = take(chars.toReversed(), room * 0.4).reverse();
  const head = take(chars, room * 0.6 - 1);
  return t("appGroupDeleteTitle", { name: `${head.join("")}…${tail.join("")}` });
}

interface Targets {
  /** 这台主机上的任务。 */
  local: string[];
  /** 下发到其他设备的任务。 */
  remote: DownloadTaskView[];
  /** 第一个任务的名称。 */
  name: string;
  /** 这台主机上的都已下载完，没有半成品要清理。 */
  finished: boolean;
}

function targetsOf({ data }: PageHost, taskIds: readonly string[]): Targets {
  const targets: Targets = { local: [], remote: [], name: "", finished: true };
  for (const taskId of taskIds) {
    const task = data.peekTask(taskId);
    const view = task === undefined ? downloads.view(remoteKey(taskId)) : undefined;
    if (task !== undefined) {
      targets.local.push(taskId);
      targets.finished &&= stateOf(task) === "completed";
    } else if (view !== undefined) targets.remote.push(view);
    else continue;
    targets.name ||= nameOrLink(task?.fileName || view?.name || "", task?.url || view?.url || "");
  }
  return targets;
}

interface Plan {
  /** 在哪些机器上删除；哪几个只删记录、为什么。 */
  notes: string[];
  keep: { label: string; detail: string };
  /** 连文件一起删的后果；谁的文件都删不到时为 `null`，不给这个做法。 */
  files: string | null;
}

function planOf(host: PageHost, { local, finished }: Targets, remote: readonly DownloadTaskView[]): Plan {
  const receiver = receivers(host.data);
  const alone = local.length + remote.length === 1;
  const places = new Set<string>();
  const unsure = new Set<string>();
  const records = new Map<string, number>();
  let reached = 0;
  // 只涉及这台手机时不用写出来。
  if (local.length > 0 && (remote.length > 0 || host.hostId !== LOCAL_HOST_ID)) places.add(host.name());
  for (const view of remote) {
    const to = receiver(view.toDevice);
    const removal = removalOf(view, to);
    if (takesFiles(removal)) {
      reached += 1;
      places.add(to.name);
      if (removal === "unsure") unsure.add(to.name);
    } else {
      const reason = alone
        ? removalText(removal, to.name)
        : t(removal === "later" ? "appRemoteUnreached" : "appRemoteEnded", { device: to.name });
      records.set(reason, (records.get(reason) ?? 0) + 1);
    }
  }
  const { n, reasons } = tally(records);
  const record = alone ? reasons : t("appDeleteRecords", { n, reasons });
  if (local.length + reached === 0) {
    return { notes: [], keep: { label: t("appRemoteDeleteRecord"), detail: record }, files: null };
  }
  const notes: string[] = [];
  if (places.size > 0) notes.push(t("appDeleteOn", { host: [...places].join(" · ") }));
  if (unsure.size > 0) notes.push(t("appRemoteDeleteUnsure", { device: [...unsure].join(" · ") }));
  if (n > 0) notes.push(record);
  return {
    notes,
    // 命令送得到的远程任务都还没下载完。
    keep: { label: t("appGroupDeleteKeep"), detail: t(finished && reached === 0 ? "appDeleteKeepDone" : "appGroupDeleteKeepDetail") },
    files: n > 0 ? t("appDeleteFilesExcept", { n }) : t("appDeleteFilesDetail"),
  };
}

export function DeleteTasksSheet(props: { params: { taskIds: readonly string[] }; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  // 任务删除后就查不到了，退场期间仍要显示原来的内容。
  const targets = untracked(() => targetsOf(host, props.params.taskIds));
  const { local, remote, name } = targets;
  const count = local.length + remote.length;
  /** 面板开着时其他设备上的任务可能下载完，设备可能离线，写明的后果随之改变。 */
  let views: readonly DownloadTaskView[] = remote;
  const plan = computed(() => {
    views = views.map((view) => downloads.view(view.key) ?? view);
    return planOf(host, targets, views);
  });
  const working = signal<"keep" | "files" | null>(null);

  const remove = async (kind: "keep" | "files") => {
    working.set(kind);
    const outcome = await deleteTasks(local, views, kind === "files", host);
    working.set(null);
    if (outcome.failed === 0) Haptics.notification("success");
    report(outcome, (n) => t("appDeletedCount", { n }));
    props.sheet.onClose();
  };

  return (
    <ConfirmPanel
      {...props.sheet}
      title={count === 1 ? titleFor(name) : t("appDeleteTitleMany", { n: count })}
      message={remote.length === 0 ? plan().notes[0] : undefined}
      actions={[
        {
          id: "keep",
          ...plan().keep,
          icon: "list",
          busy: working() === "keep",
          disabled: host.data.readonly(),
          onPress: () => void remove("keep"),
        },
        ...[plan().files].filter((detail) => detail !== null).map((detail) => ({
          id: "files",
          label: t("deleteTaskAndFile"),
          detail,
          icon: "trash-2" as const,
          destructive: true,
          busy: working() === "files",
          disabled: host.data.readonly(),
          onPress: () => void remove("files"),
        })),
      ]}
      testID="delete-tasks"
    >
      {/* 涉及的设备可能很多：放在能滚动的内容里，不挤走下面的做法。 */}
      <If when={remote.length > 0 && plan().notes.length > 0}>
        <View class="gap-1">
          <Each of={plan().notes} key={(note) => note}>
            {(note) => (
              <Text variant="meta" tone="muted">
                {note()}
              </Text>
            )}
          </Each>
        </View>
      </If>
    </ConfirmPanel>
  );
}
