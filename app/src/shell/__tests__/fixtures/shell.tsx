// 测试用界面：几张最小的页面与面板，只经登记表接入真实的壳层。
import type { JSX } from "nsh";
import { cleanup, signal, View } from "nsh";
import { sampleCapture } from "../../../bridge/fake/host";
import { Button, Field, Page, PageHostContext, Sheet, Text } from "../../../ui";
import {
  HostBanner,
  HostTag,
  openCapture,
  registerRoute,
  registerSelection,
  registerSheet,
  registerTab,
  router,
  type SelectionRequest,
  selections,
  settleCapture,
  type SheetControl,
  type Sheets,
  toast,
  usePageState,
} from "../..";
import { session } from "../../../store";
import { boot } from "../../boot";

/** 网页触发的下载：排队等前面的面板，关闭后再打开下一个。 */
function webDownload(id: string, onClosed?: () => void): void {
  const links = [{ url: `https://web.example.com/${id}`, fileName: null, size: null }];
  openCapture(sampleCapture({ id, source: "browser", links }), { wait: true, onClosed });
}

function Downloads(): JSX.Element {
  const note = usePageState("note", () => "");
  const picking = usePageState<boolean>("picking", () => false);
  const detail = () => {
    const route = router.detail();
    return route?.name === "task" ? route.taskId : "无";
  };
  return (
    <Page
      title="下载页"
      tag={<HostTag />}
      banner={<HostBanner />}
      selection={
        picking()
          ? { title: "已选 1 项", allSelected: false, onDone: () => picking.set(false), onSelectAll: () => {} }
          : null
      }
    >
      <Text>{`选中 ${detail()}`}</Text>
      <Field label="备注" value={note()} onChange={(text) => note.set(text)} />
      <Button label="打开任务" onPress={() => router.open({ name: "task", taskId: "t1" })} />
      <Button label="进入多选" onPress={() => picking.set(true)} />
      <Button
        label="连开两个面板"
        onPress={() => {
          router.present({ name: "newTask" });
          router.present({ name: "hosts" });
        }}
      />
      <Button label="找回选择" onPress={() => selections.resume()} />
      <Button label="打开网页" onPress={() => router.open({ name: "search" })} />
      <Button label="打开未登记页面" onPress={() => router.open({ name: "queues" })} />
      <Button label="打开未登记面板" onPress={() => router.present({ name: "signIn" })} />
    </Page>
  );
}

function Feeds(): JSX.Element {
  return (
    <Page title="订阅页">
      <Text>条目</Text>
      <Button label="打开订阅源" onPress={() => router.open({ name: "rssSource", sourceId: "s1" })} />
    </Page>
  );
}

function Settings(): JSX.Element {
  return (
    <Page title="设置页">
      <Text>设置首页</Text>
      <Each of={Array.from({ length: 60 }, (_, index) => `第 ${index + 1} 项`)}>{(line) => <Text>{line()}</Text>}</Each>
    </Page>
  );
}

/** 只存在视图里的输入：视图重建就会丢。 */
function Draft(): JSX.Element {
  const text = signal("");
  return <Field label="草稿" value={text()} onChange={(next) => text.set(next)} />;
}

/** 任务换了编号：`t1` 变成 `t1+`。 */
function Replace(props: { from: string }): JSX.Element {
  const task = (taskId: string) => ({ name: "task", taskId }) as const;
  return <Button label="换成新编号" onPress={() => router.replace(task(props.from), task(`${props.from}+`))} />;
}

/** 同时存在的网页视图数；真实的浏览器页由一个原生组件显示，多出一份就会互相争抢。 */
const webViews = signal(0);

/** 盖满窗口、自带底部工具栏的页；点过链接后，返回先退回上一个网页。 */
function WebPage(): JSX.Element {
  const host = PageHostContext();
  const followed = usePageState<boolean>("followed", () => false);
  webViews.update((count) => count + 1);
  cleanup(() => webViews.update((count) => count - 1));
  return (
    <Page title="网页" variant="bare" popOnBack={!followed()} onBackPress={() => followed.set(false)}>
      <View class="flex-1" testID="web-content">
        <Text>{followed() ? "第二个网页" : "第一个网页"}</Text>
        <Text>{`网页视图 ${webViews()} 个`}</Text>
        <Button label="点链接" onPress={() => followed.set(true)} />
        <Button
          label="填写时网页触发下载"
          onPress={() => {
            router.present({ name: "newTask" });
            webDownload("w1", () => webDownload("w2"));
          }}
        />
        <Button label="查看任务" onPress={() => router.open({ name: "task", taskId: "t2" })} />
        <Button label="复制网址" onPress={() => toast.show({ text: "已复制" })} />
      </View>
      <View class="h-24" onLayout={({ bounds }) => host?.onFooter(bounds.size.height)} testID="web-toolbar" />
    </Page>
  );
}

function NewTask(props: { params: Sheets["newTask"]; sheet: SheetControl }): JSX.Element {
  return (
    <Sheet {...props.sheet} title="新建面板">
      <Text>{props.params.capture?.links[0]?.url ?? "没有链接"}</Text>
      <Button
        label="提交"
        onPress={() => {
          if (props.params.capture) settleCapture(props.params.capture.id, "created");
          props.sheet.onClose();
        }}
      />
    </Sheet>
  );
}

function Quality(props: { requests: readonly SelectionRequest<"hls">[]; sheet: SheetControl }): JSX.Element {
  const answer = async () => {
    const [request] = props.requests;
    if (request === undefined) return;
    await session.rpc.daemon.selection.resolve({ requestId: request.requestId, outcome: { kind: "hls", index: 0 } });
  };
  return (
    <Sheet {...props.sheet} title={`画质 ${props.requests[0]?.taskId}`}>
      <Button label="选第一项" onPress={() => void answer()} />
    </Sheet>
  );
}

registerTab("downloads", { page: Downloads });
registerTab("rss", { page: Feeds });
registerTab("settings", { page: Settings });
registerRoute("rssSource", (props) => (
  <Page title={`订阅源 ${props.params.sourceId}`} variant="pushed">
    <Draft />
    <Button label="源网站" onPress={() => router.push({ name: "search" })} />
  </Page>
));
registerRoute("search", WebPage, { cover: true });
registerRoute("task", (props) => (
  <Page
    title={`任务 ${props.params.taskId}`}
    variant="pushed"
    footer={<Button block label="打开文件" onPress={() => toast.show({ text: "没有能打开它的应用" })} />}
  >
    <Draft />
    <Button label="再进一层" onPress={() => router.push({ name: "group", groupId: "g1" })} />
    <Button label="来源网页" onPress={() => router.push({ name: "search" })} />
    <Replace from={props.params.taskId} />
  </Page>
));
registerRoute("group", (props) => (
  <Page title={`任务组 ${props.params.groupId}`} variant="pushed">
    <Draft />
    <Replace from="t1" />
  </Page>
));
registerRoute("settings", (props) => (
  <Page title={`设置项 ${props.params.page}`} variant="pushed">
    <Button label="说明网页" onPress={() => router.open({ name: "search" })} />
  </Page>
));
registerSheet("newTask", NewTask);
registerSheet("hosts", (props) => (
  <Sheet {...props.sheet} title="主机面板">
    <Text>主机列表</Text>
  </Sheet>
));
registerSelection({ type: "hls", component: Quality });

void boot();
