// 页面底部的操作区：右侧一个主按钮，左侧几个次按钮合成一组，都取自任务动作登记表；其余在「更多」菜单。
import type { JSX } from "nsh";
import { computed, signal, View } from "nsh";
import type { TaskDto } from "../../shared/protocol";
import { type TaskActionEntry, taskAction, taskActions, usePageHost } from "../../shell";
import { Button, IconButton, IconButtonGroup, type IconName, isLargeText } from "../../ui";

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

  return (
    <If when={shown()[0]}>
      {(main) => (
        // 读屏先读主按钮。
        <View class={isLargeText() ? "gap-3" : "flex-row-reverse items-center justify-between gap-3"} style={THROUGH}>
          {/* 大字号下主按钮独占一行，文字不被截断。 */}
          <View class={isLargeText() ? "self-stretch" : "min-w-36"}>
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
          <If when={shown().length > 1}>
            <View class="flex-row" style={THROUGH}>
              <IconButtonGroup>
                <Each of={shown().slice(1)} key={(item) => item.id}>
                  {(item) => (
                    <IconButton
                      icon={item().icon}
                      label={item().label}
                      busy={running() === item().id}
                      disabled={item().disabled}
                      onPress={() => void run(item().id)}
                      testID={`task-action-${item().id}`}
                    />
                  )}
                </Each>
              </IconButtonGroup>
            </View>
          </If>
        </View>
      )}
    </If>
  );
}
