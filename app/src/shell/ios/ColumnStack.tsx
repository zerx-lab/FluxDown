// iOS 双栏的一栏：把标签栈里的一段显示成单独的系统导航栈，有自己的标题栏、返回与侧滑。
import type { JSX } from "nsh";
import { effect, untracked } from "nsh";
import { createNavStack, NavStack } from "nsh/base";
import type { TabKey } from "../routes";
import { type StackEntry, stackOf } from "../stacks";

export interface ColumnStackProps {
  tab: TabKey;
  /** 这一栏显示的页，至少一页。 */
  entries: readonly StackEntry[];
  children: (entry: StackEntry) => JSX.Element;
}

/** 总栈变了这一栏跟着变；用户在这一栏里返回，就从总栈里移除那一页。 */
export function ColumnStack(props: ColumnStackProps): JSX.Element {
  const column = createNavStack<StackEntry>(untracked(() => [...props.entries]));
  effect(() => {
    const { entries } = props;
    const shown = untracked(column.routes);
    // 清空时整栏随后由外层取下；先留着最后一页，免得露出空的导航栈。
    if (entries.length === 0 || (shown.length === entries.length && shown.every((entry, index) => entry === entries[index]))) return;
    column.setRoutes([...entries]);
  });
  return (
    <NavStack
      state={column}
      class="flex-1"
      onChange={({ routes }) => {
        const popped = untracked(() => props.entries).filter((entry) => !routes.includes(entry));
        for (const entry of popped) stackOf(props.tab).remove(entry);
      }}
    >
      {(entry) => props.children(entry)}
    </NavStack>
  );
}
