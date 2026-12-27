// 多选时底部栏位置的操作条。
import type { JSX } from "nsh";
import { untracked, View } from "nsh";
import { t } from "../../i18n";
import type { DownloadTaskView, RowKey } from "../../shared/downloads";
import { localKey, remoteCan } from "../../shared/downloads";
import type { TaskDto } from "../../shared/protocol";
import { downloads, task } from "../../store";
import { ActionMenu, IconButton, Text, Toolbar } from "../../ui";
import { pausable, resumable } from "./actions/rules";
import type { Picked, Picks } from "./picks";
import { pickedButtons, pickedMenu, type RowButton } from "./rowActions";

interface Need {
  local: (task: TaskDto) => boolean;
  remote: (view: DownloadTaskView) => boolean;
}

/** 立即生效的动作，全部做成就退出多选；值是「还需要处理」的条件。 */
const LEAVES: Partial<Record<string, Need>> = {
  pause: { local: pausable, remote: (view) => remoteCan(view, "pause") },
  resume: { local: resumable, remote: (view) => remoteCan(view, "resume") },
};

/** 命令返回时，各任务的新状态可能还在路上。 */
const SETTLE_POLL_MS = 150;
const SETTLE_POLLS = 10;

const keysOf = ({ tasks, remote }: Picked): RowKey[] => [
  ...tasks.map(({ taskId }) => localKey(taskId)),
  ...remote.map(({ key }) => key),
];

/** 现在仍然符合 `need` 的。 */
function waitingFor({ tasks, remote }: Picked, need: Need): Set<RowKey> {
  return untracked(() => {
    const keys = new Set<RowKey>();
    for (const { taskId } of tasks) {
      const now = task(taskId);
      if (now !== undefined && need.local(now)) keys.add(localKey(taskId));
    }
    for (const { key } of remote) {
      const now = downloads.view(key);
      if (now !== undefined && need.remote(now)) keys.add(key);
    }
    return keys;
  });
}

export function SelectionBar(props: { picks: Picks }): JSX.Element {
  const buttons = () => pickedButtons(props.picks.picked());
  const menu = () => pickedMenu(props.picks.picked());
  const reasons = () => [...new Set(buttons().map(({ reason }) => reason))].filter((reason) => reason !== null);
  const run = async (button: RowButton) => {
    const { picks } = props;
    const need = LEAVES[button.id];
    const round = untracked(picks.round);
    if (need === undefined || round === null) {
      await button.run();
      return;
    }
    const picked = untracked(picks.picked);
    const before = waitingFor(picked, need).size;
    if (await button.run()) {
      if (untracked(picks.round) === round) picks.stop();
      return;
    }
    // 没有全部做成：只留下还需要处理的。一个都没有变（如取消了确认）时，选中的原样不动。
    for (let poll = 0; poll < SETTLE_POLLS && untracked(picks.round) === round; poll += 1) {
      const left = waitingFor(picked, need);
      if (left.size < before) picks.drop(round, keysOf(picked).filter((key) => !left.has(key)));
      await new Promise((resolve) => setTimeout(resolve, SETTLE_POLL_MS));
    }
  };
  return (
    <Toolbar notes={reasons()} testID="picked-actions">
      <If
        when={buttons().length > 0}
        else={
          <Text variant="meta" tone="muted">
            {t("appPickHint")}
          </Text>
        }
      >
        <Each of={buttons()} key={(button) => button.id}>
          {(button) => (
            <IconButton
              icon={button().icon}
              label={button().label}
              tone={button().destructive ? "destructive" : "default"}
              disabled={button().reason !== null}
              onPress={() => void run(button())}
              testID={`picked-${button().id}`}
            />
          )}
        </Each>
        <If when={menu().length > 0}>
          <ActionMenu
            items={menu()}
            placement="top"
            trigger={<IconButton icon="ellipsis" label={t("moreActions")} testID="picked-more" />}
          />
        </If>
      </If>
    </Toolbar>
  );
}
