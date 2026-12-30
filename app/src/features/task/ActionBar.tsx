// 页面底部的操作区：右侧一个主按钮，左侧几个圆形次按钮，都取自任务动作登记表；其余在「更多」菜单。
import type { JSX } from "nsh";
import { computed, platform, signal, View } from "nsh";
import type { TaskDto } from "../../shared/protocol";
import { type TaskActionEntry, taskAction, taskActions, usePageHost } from "../../shell";
import { Button, type IconName, isLargeText, RoundButton } from "../../ui";

interface Shown {
  id: string;
  label: string;
  icon: IconName;
  disabled: boolean;
}

const reasonFor = (entry: TaskActionEntry, tasks: readonly TaskDto[]): string | null => {
  const state = entry.state(tasks);
  return typeof state === "object" ? state.reason : null;
};

/** 操作区里有按钮不能用的原因。操作区浮在内容上，写不下文字，由头部的卡片说明。 */
export function blockedReason(task: TaskDto): string | null {
  for (const entry of taskActions("detail", "bar", [task])) {
    const reason = reasonFor(entry, [task]);
    if (reason !== null) return reason;
  }
  return null;
}

/** 重连期间不能改动主机；打开、分享、复制只用到本机，不受影响。 */
const toShown = (entry: TaskActionEntry, tasks: readonly TaskDto[], readonly: boolean): Shown => ({
  id: entry.id,
  label: entry.label(tasks),
  icon: entry.icon(tasks),
  disabled: reasonFor(entry, tasks) !== null || (entry.section !== "use" && readonly),
});

const sameShown = (left: readonly Shown[], right: readonly Shown[]): boolean =>
  left.length === right.length && JSON.stringify(left) === JSON.stringify(right);

/** 两侧之间的空处不挡住下面的内容。 */
const THROUGH = { pointerEvents: "box-none" } as const;

export function ActionBar(props: { taskId: string }): JSX.Element {
  const { data } = usePageHost();
  // 任务每秒都在变，按钮只在自己的文字、图标或可用性变化时更新。
  const shown = computed<readonly Shown[]>(
    () => {
      const dto = data.task(props.taskId);
      return dto === undefined ? [] : taskActions("detail", "bar", [dto]).map((entry) => toShown(entry, [dto], data.readonly()));
    },
    { equals: sameShown },
  );
  const running = signal<string | null>(null);
  const run = async (id: string) => {
    const dto = data.peekTask(props.taskId);
    const entry = taskAction(id);
    if (dto === undefined || entry === undefined || running() !== null) return;
    running.set(id);
    try {
      await entry.run([dto]);
    } finally {
      running.set(null);
    }
  };
  // 实底的操作区占满一行；浮动的只占右侧。大字号下主按钮独占一行，文字不被截断。
  const mainSize = () => (isLargeText() ? "self-stretch" : platform.os === "ios" ? "min-w-36" : "min-w-0 flex-1");

  return (
    <If when={shown()[0]}>
      {(main) => (
        // 读屏先读主按钮。
        <View class={isLargeText() ? "gap-3" : "flex-row-reverse items-center justify-between gap-3"} style={THROUGH}>
          <View class={mainSize()}>
            <Button
              block
              hero
              // 正在下载时「暂停」只是备用，强调色让给进度；停着时「继续」才是要按的那个。
              variant={main().icon === "pause" || main().icon === "square-check" ? "tonal" : "primary"}
              label={main().label}
              icon={main().icon}
              busy={running() === main().id}
              disabled={main().disabled}
              onPress={() => void run(main().id)}
              testID="task-main-action"
            />
          </View>
          <View class="flex-row gap-3" style={THROUGH}>
            <Each of={shown().slice(1)} key={(item) => item.id}>
              {(item) => (
                <RoundButton
                  size={48}
                  tone="muted"
                  icon={item().icon}
                  label={item().label}
                  busy={running() === item().id}
                  disabled={item().disabled}
                  onPress={() => void run(item().id)}
                  testID={`task-action-${item().id}`}
                />
              )}
            </Each>
          </View>
        </View>
      )}
    </If>
  );
}
