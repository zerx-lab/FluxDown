// 测试用界面：滑动行、多选行、拖动排序。
import { mount, Scroll, signal, Text, View } from "nsh";
import { ReorderList } from "../../ReorderList";
import { Row } from "../../Row";
import { SelectableRow } from "../../SelectableRow";
import { SwipeRow } from "../../SwipeRow";

const log = signal("-");
const readonly = signal(false);
const reused = signal("b");
const selecting = signal(true);
const selected = signal<ReadonlySet<string>>(new Set(["s1"]));
const order = signal(["甲", "乙", "丙", "丁"]);

function Swipe(props: { id: string; name: string }) {
  return (
    <SwipeRow
      id={props.id}
      disabled={readonly()}
      leading={{ label: "暂停", icon: "pause", onTrigger: (by) => log.set(`${by} 暂停 ${props.name}`) }}
      trailing={{ label: `删除 ${props.name}`, icon: "trash-2", tone: "destructive", onTrigger: (by) => log.set(`${by} 删除 ${props.name}`) }}
    >
      <View testID={`swipe-${props.name}`} class="h-16 justify-center">
        <Text>{props.name}</Text>
      </View>
    </SwipeRow>
  );
}

function App() {
  return (
    <Scroll class="flex-1">
      <Text>{log()}</Text>
      <Text>{`选中 ${[...selected()].join("") || "无"}`}</Text>
      <Text>{`顺序 ${order().join("")}`}</Text>
      <Text onPress={() => readonly.set(true)}>设为只读</Text>
      <Text onPress={() => reused.set("c")}>换成另一项</Text>
      <Text onPress={() => selecting.set(false)}>结束多选</Text>
      <Swipe id="a" name="A" />
      <Swipe id={reused()} name="B" />
      <Each of={["s1", "s2", "s3", "s4"]}>
        {(id) => (
          <SelectableRow
            selecting={selecting()}
            selected={selected().has(id())}
            onSelect={(on) =>
              selected.update((keys) => {
                const next = new Set(keys);
                if (on) next.add(id());
                else next.delete(id());
                return new Set([...next].sort());
              })
            }
            accessibilityLabel={`项 ${id()}`}
            testID={id()}
          >
            <View class="h-14 justify-center" onPress={() => log.set(`打开 ${id()}`)}>
              <Text>{`内容 ${id()}`}</Text>
            </View>
          </SelectableRow>
        )}
      </Each>
      <Row title="没有控件" onPress={() => {}} testID="row-plain" />
      <Row title="点图标也是复制" onPress={() => {}} accessory="copy" testID="row-copy" />
      <Row title="只读才有控件" onPress={() => {}} control={<If when={readonly()}><View class="size-12" /></If>} testID="row-control" />
      <Row
        title="两种控件都可能没有"
        onPress={() => {}}
        control={
          <>
            <If when={readonly()}>
              <View class="size-12" />
            </If>
            <If when={false}>
              <View class="size-12" />
            </If>
          </>
        }
        testID="row-parts"
      />
      <Row title="尾部短" description={"说明".repeat(12)} trailing={<View testID="end-short" class="h-9 w-24" />} testID="row-short" />
      <Row title="尾部长" description={"说明".repeat(12)} trailing={<View testID="end-long" class="h-9 w-64 max-w-full" />} testID="row-long" />
      <ReorderList items={order()} keyOf={(item) => item} labelOf={(item) => item} onReorder={(items) => order.set(items)}>
        {(item) => <Row title={item()} />}
      </ReorderList>
    </Scroll>
  );
}

mount(App);
