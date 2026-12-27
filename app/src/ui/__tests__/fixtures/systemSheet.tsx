// 测试用界面：iOS 系统面板的三种高度、拦下关闭、叠两层。
import { mount, Scroll, signal, Text, View } from "nsh";
import { Button } from "../../Button";
import { Field } from "../../Field";
import { type SelectOption, SelectSheet } from "../../SelectSheet";
import { Sheet, type SheetCloseReason } from "../../Sheet";
import { SheetAsks } from "../../SheetAsks";

type Open = "auto" | "half" | "full" | "kept" | null;

const QUEUES: readonly SelectOption[] = [
  { key: "main", label: "默认队列" },
  { key: "night", label: "夜间" },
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
  const inner = signal(false);
  const name = signal("");
  const queue = signal("main");
  /** 有内容时不让关的那个面板，有没有事先说明。 */
  const declared = signal(false);
  const events = signal<readonly string[]>([]);
  const say = (event: string) => events.update((all) => [...all, event]);
  const show = (next: Open) => {
    name.set("");
    events.set([]);
    open.set(next);
  };
  const close = ({ reason }: { reason: SheetCloseReason }) => {
    say(reason);
    open.set(null);
  };
  const exited = () => say("exited");
  return (
    <View class="flex-1 gap-4 pt-10">
      <Text testID="events">{events().join(" ")}</Text>
      <Button label="随内容" onPress={() => show("auto")} />
      <Button label="半屏" onPress={() => show("half")} />
      <Button label="全高" onPress={() => show("full")} />
      <Button
        label="会先问"
        onPress={() => {
          declared.set(true);
          show("kept");
        }}
      />
      <Button
        label="没有说明"
        onPress={() => {
          declared.set(false);
          show("kept");
        }}
      />
      <Sheet
        open={open() === "auto"}
        onClose={close}
        onExited={exited}
        title="随内容的面板"
        testID="auto"
        footer={<Button label="保存" onPress={() => close({ reason: "button" })} />}
      >
        <Field label="名称" value={name()} onChange={(value) => name.set(value)} />
        <Button label="选择队列" onPress={() => inner.set(true)} />
        <SelectSheet
          open={inner()}
          onClose={() => inner.set(false)}
          title="队列"
          testID="inner"
          options={QUEUES}
          selected={queue()}
          onSelect={(key) => queue.set(key)}
        />
      </Sheet>
      <Sheet open={open() === "half"} onClose={close} onExited={exited} title="半屏的面板" size="half" testID="half">
        <Rows />
      </Sheet>
      <Sheet
        open={open() === "full"}
        onClose={close}
        onExited={exited}
        title="全高的面板"
        size="full"
        scroll={false}
        testID="full"
        footer={<Button label="保存" onPress={() => close({ reason: "button" })} />}
      >
        <Scroll class="min-h-0 flex-1">
          <Rows />
        </Scroll>
      </Sheet>
      <SheetAsks.Provider value={() => declared() && name() !== ""}>
        <Sheet
          open={open() === "kept"}
          onClose={(event) => (name() === "" ? close(event) : say(`kept:${event.reason}`))}
          onExited={exited}
          title="有内容时不让关"
          testID="kept"
        >
          <Field label="名称" value={name()} onChange={(value) => name.set(value)} />
        </Sheet>
      </SheetAsks.Provider>
    </View>
  );
}

mount(App);
