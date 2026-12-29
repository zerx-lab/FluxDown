// 测试用界面：面板、选择面板、确认面板、短提示。
import { mount, Scroll, signal, Text, View } from "nsh";
import { Button } from "../../Button";
import { ConfirmPanel } from "../../ConfirmPanel";
import { Field } from "../../Field";
import { Sheet } from "../../Sheet";
import { type SelectOption, SelectSheet } from "../../SelectSheet";
import { Toast, type ToastContent } from "../../Toast";

type Open = "sheet" | "locked" | "half" | "list" | "single" | "multiple" | "confirm" | null;

const QUEUES: SelectOption[] = [
  { key: "main", label: "默认队列" },
  { key: "night", label: "夜间", detail: "23:00 开始" },
  { key: "slow", label: "限速", detail: "已停用", disabled: true },
];

/** 比全高的面板还长。 */
function Rows() {
  return (
    <View>
      {Array.from({ length: 16 }, (_, index) => (
        <View class="h-14" testID={`row-${index + 1}`}>
          <Text>{`第 ${index + 1} 行`}</Text>
        </View>
      ))}
    </View>
  );
}

function App() {
  const open = signal<Open>(null);
  const log = signal("-");
  const queue = signal<string | null>("main");
  const queues = signal<readonly string[]>(["night"]);
  const toast = signal<ToastContent | null>(null);
  const note = signal("");
  const close = (name: string) => (event: { reason: string }) => {
    log.set(`${name}:${event.reason}`);
    open.set(null);
  };
  return (
    <View class="flex-1 gap-4 pt-10">
      <Text testID="log">{log()}</Text>
      <Text testID="queue">{queue()}</Text>
      <Text testID="queues">{queues().join("+")}</Text>
      <Button label="打开面板" onPress={() => open.set("sheet")} />
      <Button label="打开锁定面板" onPress={() => open.set("locked")} />
      <Button label="打开半屏面板" onPress={() => open.set("half")} />
      <Button label="打开自带滚动的面板" onPress={() => open.set("list")} />
      <Button label="打开单选" onPress={() => open.set("single")} />
      <Button label="打开多选" onPress={() => open.set("multiple")} />
      <Button label="打开确认" onPress={() => open.set("confirm")} />
      <Button label="长提示" onPress={() => toast.set({ id: 2, tone: "error", text: "没有连上「Living Room Synology DS923」：地址或端口不对，或者那台机器没有开机" })} />
      <Button label="提示" onPress={() => toast.set({ id: 1, text: "已复制", action: { label: "撤销", onPress: () => log.set("undo") } })} />
      <Sheet
        open={open() === "sheet"}
        onClose={close("sheet")}
        onExited={() => log.update((text) => `${text}:exited`)}
        title="面板"
        testID="sheet"
        footer={<Button label="保存" onPress={() => close("sheet")({ reason: "saved" })} />}
      >
        <Field label="备注" value={note()} onChange={(value) => note.set(value)} />
      </Sheet>
      <Sheet open={open() === "locked"} onClose={close("locked")} title="锁定面板" dismissible={false}>
        <Button label="结束" onPress={() => close("locked")({ reason: "finished" })} />
      </Sheet>
      <Sheet open={open() === "half"} onClose={close("half")} title="半屏面板" size="half" footer={<Button label="保存" onPress={() => close("half")({ reason: "saved" })} />}>
        <Rows />
      </Sheet>
      <Sheet
        open={open() === "list"}
        onClose={close("list")}
        title="自带滚动"
        size="full"
        scroll={false}
        footer={<Button label="保存" onPress={() => close("list")({ reason: "saved" })} />}
      >
        <Scroll class="min-h-0 flex-1">
          <Rows />
        </Scroll>
      </Sheet>
      <SelectSheet
        open={open() === "single"}
        onClose={close("single")}
        title="队列"
        options={QUEUES}
        selected={queue()}
        onSelect={(key) => queue.set(key)}
        searchable
      />
      <SelectSheet
        open={open() === "multiple"}
        onClose={close("multiple")}
        title="多个队列"
        multiple
        options={QUEUES}
        selected={queues()}
        onChange={(keys) => queues.set(keys)}
      />
      <ConfirmPanel
        open={open() === "confirm"}
        onClose={close("confirm")}
        title="删除任务?"
        message="在「客厅 NAS」上"
        actions={[
          { id: "keep", label: "删除任务，保留文件", onPress: () => close("confirm")({ reason: "keep" }) },
          { id: "purge", label: "删除任务和文件", destructive: true, onPress: () => close("confirm")({ reason: "purge" }) },
        ]}
      />
      <Toast toast={toast()} onDismiss={() => toast.set(null)} />
      <Text testID="end">页面末尾</Text>
    </View>
  );
}

mount(App);
