// 测试用界面：有没保存内容的页与面板；保存要等主机答复，答复后页面关闭自己。
import type { JSX } from "nsh";
import { host, signal } from "nsh";
import { hosts, session } from "../../../store";
import { Button, Field, Page, Sheet, Text } from "../../../ui";
import {
  HostScoped,
  registerRoute,
  registerSheet,
  registerTab,
  router,
  type SheetControl,
  useClosePage,
  usePageHost,
  useUnsaved,
} from "../..";
import { boot } from "../../boot";

/** 主机答复保存请求时执行。 */
let onSaved = () => {};

function Editor(): JSX.Element {
  const { name } = usePageHost();
  const address = signal("");
  const closePage = useClosePage();
  useUnsaved(
    () => address() !== "",
    () => "推送目标",
  );
  return (
    <Page title={`编辑 ${name()}`} variant="pushed">
      <Field label="地址" value={address()} onChange={(text) => address.set(text)} testID="address" />
      <Button
        label="保存"
        onPress={() => {
          onSaved = closePage;
        }}
      />
      <Button label="查看说明" onPress={() => router.push({ name: "group", groupId: "g1" })} />
    </Page>
  );
}

function Panel(props: { sheet: SheetControl }): JSX.Element {
  const key = signal("");
  useUnsaved(
    () => key() !== "",
    () => "网站规则",
  );
  return (
    <Sheet {...props.sheet} title="编辑面板">
      <Field label="网站" value={key()} onChange={(text) => key.set(text)} testID="site" />
    </Sheet>
  );
}

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="打开任务" onPress={() => router.open({ name: "task", taskId: "t1" })} />
    </Page>
  ),
});
registerTab("rss", {
  page: () => (
    <Page title="订阅页">
      <Button label="过滤规则" onPress={() => router.open({ name: "queues" })} />
    </Page>
  ),
});
registerTab("settings", {
  page: () => (
    <Page title="设置页">
      <Button label="推送目标" onPress={() => router.open({ name: "queues" })} />
      <Button label="外观" onPress={() => router.open({ name: "settings", page: "appearance" })} />
      <Button label="打开编辑面板" onPress={() => router.present({ name: "addRssSource" })} />
    </Page>
  ),
});
registerRoute("queues", () => <HostScoped>{() => <Editor />}</HostScoped>);
registerRoute("settings", (props) => (
  <Page title={`设置项 ${props.params.page}`} variant="pushed">
    <Text>没有输入</Text>
  </Page>
));
registerRoute("task", (props) => (
  <Page title={`任务 ${props.params.taskId}`} variant="pushed">
    <Text>进度</Text>
  </Page>
));
registerRoute("group", () => (
  <Page title="说明" variant="pushed">
    <Text>怎样填写</Text>
  </Page>
));
registerSheet("addRssSource", (props) => <Panel sheet={props.sheet} />, { hostScoped: true });

host.on("test.saved", () => onSaved());
host.on("test.showFeeds", () => router.showFeeds());
host.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));
host.on("test.removeHost", (hostId) => void hosts.remove(String(hostId)));
void boot();
