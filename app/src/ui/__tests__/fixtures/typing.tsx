// 测试用界面：带输入框的面板。标题说明、多个输入框、说明行与两个上下排的按钮，都比矮窗口剩下的高度高；
// 另有两个标题是超长文件名的面板。
import { mount, signal, Text, View } from "nsh";
import { Button } from "../../Button";
import { Field, SearchField } from "../../Field";
import { Sheet } from "../../Sheet";

type Open = "auto" | "full" | "list" | "long" | "longList" | null;

const LONG_NAME = `${"没有空格也没有标点的超长种子文件名".repeat(8)}.torrent`;

function App() {
  const open = signal<Open>(null);
  const values = signal<readonly string[]>(["", "", ""]);
  const pressed = signal("-");
  const query = signal("");
  const put = (index: number, value: string) => values.update((all) => all.map((old, at) => (at === index ? value : old)));
  const footer = () => (
    <View class="gap-2">
      <Button block label="连接" onPress={() => pressed.set("连接")} testID="primary" />
      <Button block variant="ghost" label="稍后" onPress={() => pressed.set("稍后")} testID="secondary" />
    </View>
  );
  const fields = () => (
    <>
      {["地址", "访问密钥", "备注"].map((label, index) => (
        <View testID={`field-${index}`}>
          <Field
            label={label}
            hint="在电脑端的设置里查看"
            value={values()[index] ?? ""}
            onChange={(value) => put(index, value)}
            testID={`input-${index}`}
          />
        </View>
      ))}
    </>
  );
  const close = () => open.set(null);
  return (
    <View class="flex-1 bg-background pt-12">
      <Text>{`按了 ${pressed()}`}</Text>
      <Text onPress={() => open.set("auto")}>打开随内容的面板</Text>
      <Text onPress={() => open.set("full")}>打开全高面板</Text>
      <Text onPress={() => open.set("list")}>打开自带滚动的面板</Text>
      <Text onPress={() => open.set("long")}>打开长标题面板</Text>
      <Text onPress={() => open.set("longList")}>打开长标题列表</Text>
      <Sheet
        open={open() === "auto"}
        onClose={close}
        title="添加主机"
        description="填写电脑端显示的地址与访问密钥"
        footer={footer()}
        testID="sheet"
      >
        {fields()}
      </Sheet>
      <Sheet
        open={open() === "full"}
        onClose={close}
        size="full"
        title="添加主机"
        description="填写电脑端显示的地址与访问密钥"
        footer={footer()}
        testID="sheet"
      >
        {fields()}
      </Sheet>
      <Sheet
        open={open() === "list"}
        onClose={close}
        size="full"
        title="选择文件"
        scroll={false}
        pinned={
          <View testID="field-0">
            <SearchField value={query()} onChange={(value) => query.set(value)} testID="input-0" />
          </View>
        }
        footer={footer()}
        testID="sheet"
      >
        <Text>列表</Text>
      </Sheet>
      <Sheet open={open() === "long"} onClose={close} title={LONG_NAME} description={LONG_NAME} testID="sheet">
        <Button block label="连接" onPress={() => pressed.set("连接")} testID="primary" />
      </Sheet>
      <Sheet open={open() === "longList"} onClose={close} size="full" title={LONG_NAME} description={LONG_NAME} scroll={false} testID="sheet">
        <Button block label="连接" onPress={() => pressed.set("连接")} testID="primary" />
      </Sheet>
    </View>
  );
}

mount(App);
