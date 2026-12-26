// 测试用界面：属于某台主机的页面与面板，和不随主机走的面板。
import type { JSX } from "nsh";
import { host, signal } from "nsh";
import { session } from "../../../store";
import { Button, Field, Page, Sheet, Text } from "../../../ui";
import {
  HostScoped,
  registerRoute,
  registerSheet,
  registerTab,
  router,
  type SheetControl,
  usePageDraft,
  usePageHost,
  usePageLeave,
  usePageState,
} from "../..";
import { boot } from "../../boot";

/** 只存在主机上、不随账号同步的一项。 */
const FOLDER = "default_save_dir";
const log = signal<readonly string[]>([]);
const record = (line: string) => log.update((lines) => [...lines, line]);

function FolderField(): JSX.Element {
  const { settings, name } = usePageHost();
  const draft = usePageDraft<string>("folder", (value, leaving) => {
    record(`${leaving ? "离开时" : "回车"}提交 ${name()} ${value}`);
    void settings.set(FOLDER, value);
  });
  return (
    <Field
      label="目录"
      value={draft.value() ?? settings.text(FOLDER)}
      onChange={(text) => draft.set(text)}
      onSubmit={() => draft.commit()}
      testID="folder"
    />
  );
}

function Queues(): JSX.Element {
  const { name } = usePageHost();
  const filter = usePageState("filter", () => "");
  usePageLeave("log", () => record(`离开 ${name()}`));
  return (
    <Page title={`队列 ${name()}`} variant="pushed">
      <Field label="筛选" value={filter()} onChange={(text) => filter.set(text)} testID="filter" />
      <FolderField />
    </Page>
  );
}

function OfHost(props: { title: string; sheet: SheetControl }): JSX.Element {
  const { name } = usePageHost();
  record(`打开${props.title}`);
  return (
    <Sheet {...props.sheet} title={`${props.title} ${name()}`}>
      <FolderField />
    </Sheet>
  );
}

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="打开队列" onPress={() => router.open({ name: "queues" })} />
      <Button
        label="连开三个面板"
        onPress={() => {
          router.present({ name: "moveToQueue", taskIds: [] });
          router.present({ name: "deleteTasks", taskIds: [] });
          router.present({ name: "newTask" });
        }}
      />
      <Text>{`记录 ${log().join("；")}`}</Text>
    </Page>
  ),
});
registerRoute("queues", () => <HostScoped>{() => <Queues />}</HostScoped>);
registerSheet("moveToQueue", (props) => <OfHost title="移动面板" sheet={props.sheet} />, { hostScoped: true });
registerSheet("deleteTasks", (props) => <OfHost title="删除面板" sheet={props.sheet} />, { hostScoped: true });
registerSheet("newTask", (props) => (
  <Sheet {...props.sheet} title="新建面板">
    <Text>{`面板记录 ${log().join("；")}`}</Text>
  </Sheet>
));

// 切换在后台完成：不经过点按，正在输入的框不会失焦。
host.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));
void boot();
