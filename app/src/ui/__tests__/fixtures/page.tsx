// 测试用界面：二级页里的多选、固定操作区、自带滚动的列表，有内容时拦住返回的表单，和一页输入框。
import { List, mount, signal, Text, View } from "nsh";
import { createNavStack, NavStack } from "nsh/base";
import { Button } from "../../Button";
import { Field, SearchField } from "../../Field";
import { Page } from "../../Page";
import { usePageScroll } from "../../pageScroll";
import { SelectableRow } from "../../SelectableRow";

const nav = createNavStack<"root" | "files" | "form" | "inputs" | "long" | "search">(["root"]);
const files = ["甲", "乙", "丙"];
const picked = signal<readonly string[] | null>(null);
const unsaved = signal(false);
const asked = signal(0);

function Form() {
  return (
    <Page
      variant="pushed"
      title="表单"
      onBack={() => nav.pop()}
      popOnBack={!unsaved()}
      onBackPress={() => asked.update((count) => count + 1)}
    >
      <Text onPress={() => unsaved.set(true)}>填写</Text>
      <Text>{`询问过 ${asked()} 次`}</Text>
    </Page>
  );
}

function Files() {
  return (
    <Page
      variant="pushed"
      title="文件"
      onBack={() => nav.pop()}
      scroll={false}
      selection={
        picked() && {
          title: `已选 ${picked()?.length} 项`,
          allSelected: picked()?.length === files.length,
          onDone: () => picked.set(null),
          onSelectAll: (all) => picked.set(all ? files : []),
        }
      }
      footer={picked() ? <Text>删除所选</Text> : undefined}
    >
      <FileList />
    </Page>
  );
}

/** 标题栏有动作，内容比矮窗口高；`saves` 时底部有操作区。 */
function Inputs(props: { count: number; saves: boolean }) {
  const values = Array.from({ length: props.count }, () => signal(""));
  return (
    <Page
      variant="pushed"
      title="代理"
      onBack={() => nav.pop()}
      actions={[{ id: "more", icon: "ellipsis", label: "更多", onPress: () => {} }]}
      footer={
        props.saves ? <Button block label="保存" onPress={() => asked.update((count) => count + 1)} testID="save" /> : undefined
      }
    >
      {values.map((value, index) => (
        <View testID={`field-${index}`}>
          <Field label={`地址 ${index}`} hint="在电脑端的设置里查看" value={value()} onChange={(next) => value.set(next)} testID={`input-${index}`} />
        </View>
      ))}
    </Page>
  );
}

/** 搜索框固定在列表上方。 */
function Search() {
  const query = signal("");
  return (
    <Page
      variant="pushed"
      title="搜索"
      onBack={() => nav.pop()}
      scroll={false}
      pinned={
        <View testID="field-0">
          <SearchField value={query()} onChange={(next) => query.set(next)} placeholder="搜索" testID="input-0" />
        </View>
      }
    >
      <FileList />
    </Page>
  );
}

function FileList() {
  const page = usePageScroll(() => files, (file) => file);
  return (
    <List {...page.list} class="flex-1" header={page.header()}>
      {(file) => (
        <SelectableRow
          selecting={picked() !== null}
          selected={picked()?.includes(file()) ?? false}
          onSelect={(on) => picked.update((all) => (on ? [...(all ?? []), file()] : (all ?? []).filter((name) => name !== file())))}
          accessibilityLabel={file()}
        >
          <Text onLongPress={() => picked.set([file()])}>{`文件 ${file()}`}</Text>
        </SelectableRow>
      )}
    </List>
  );
}

mount(() => (
  <NavStack state={nav} class="flex-1">
    {(route) =>
      route === "root" ? (
        <Page title="首页">
          <View onPress={() => nav.push("files")}>
            <Text>进入文件</Text>
          </View>
          <Text onPress={() => nav.push("form")}>进入表单</Text>
          <Text onPress={() => nav.push("inputs")}>进入输入页</Text>
          <Text onPress={() => nav.push("long")}>进入长输入页</Text>
          <Text onPress={() => nav.push("search")}>进入搜索页</Text>
          <Text>{`询问过 ${asked()} 次`}</Text>
        </Page>
      ) : route === "form" ? (
        <Form />
      ) : route === "inputs" ? (
        <Inputs count={3} saves />
      ) : route === "long" ? (
        <Inputs count={6} saves={false} />
      ) : route === "search" ? (
        <Search />
      ) : (
        <Files />
      )
    }
  </NavStack>
));
