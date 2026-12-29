// 测试用界面：点按弹出与长按弹出的菜单，条目随状态变化；输入框与跟着键盘走的操作区。
import { mount, signal, Text, View } from "nsh";
import { IconButton } from "../../Button";
import { Field } from "../../Field";
import { aboveKeyboard, typedKeyboard } from "../../ios/menusKeyboard";
import { ActionMenu, ContextMenu } from "../../menus";
import { Row } from "../../Row";
import type { ActionEntry } from "../../types";

const log = signal<readonly string[]>([]);
const offline = signal(false);
const finished = signal(false);
const busy = signal(false);
const name = signal("");
const say = (text: string) => log.update((lines) => [...lines, text]);

function entries(): ActionEntry[] {
  const reason = offline() ? "重新连接后可用" : undefined;
  const pause: ActionEntry = {
    id: "pause",
    label: "全部暂停",
    icon: "pause",
    disabled: offline(),
    detail: reason,
    onSelect: () => say(`暂停 ${offline() ? "离线" : "在线"}`),
  };
  return [
    { id: "select", label: "选择", icon: "square-check", onSelect: () => say("选择") },
    { id: "wide", label: "显示来源", checked: !offline(), onSelect: () => say("来源") },
    "divider",
    ...(finished() ? [] : [pause]),
    "divider",
    { id: "delete", label: "删除", icon: "trash-2", destructive: true, onSelect: () => say("删除") },
  ];
}

function App() {
  return (
    <View class="flex-1 gap-4 bg-background p-4">
      <Text testID="log">{log().join(" ")}</Text>
      <Text onPress={() => offline.update((value) => !value)}>切换连接</Text>
      <Text onPress={() => finished.set(true)}>全部完成</Text>
      <Text onPress={() => busy.set(true)}>开始处理</Text>
      <View testID="tap" class="self-start">
        <ActionMenu title="3 个任务" items={entries()} trigger={<IconButton icon="ellipsis" label="更多操作" busy={busy()} />} />
      </View>
      <View testID="hold">
        <ContextMenu
          title="a.iso"
          items={finished() ? [] : entries()}
          onOpenChange={(open) => say(open ? "打开" : "关闭")}
        >
          <Row title="a.iso" onPress={() => say("详情")} />
        </ContextMenu>
      </View>
      <Field label="名称" value={name()} onChange={name.set} testID="name" />
      <View testID="actions" style={{ paddingBottom: aboveKeyboard(12) }}>
        <Text>{`键盘 ${typedKeyboard()}`}</Text>
      </View>
    </View>
  );
}

mount(App);
