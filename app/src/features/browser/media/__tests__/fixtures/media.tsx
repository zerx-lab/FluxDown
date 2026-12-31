// 测试用界面：真实的壳层与浏览器；新建下载只列出收到的链接，按「开始」算建好任务。
import { host, signal } from "nsh";
import { session } from "../../../../../store";
import { boot } from "../../../../../shell/boot";
import { browserAvailable, openInBrowser, registerSheet, registerTab, settleCapture } from "../../../../../shell";
import { Button, Page, Sheet, Text } from "../../../../../ui";
import { registerBrowser } from "../../../register";
import { askExternal } from "../../external";

const answers = signal<readonly string[]>([]);

/** 网页在同一刻要求了三次；框开着时，测试发的组件事件要等它关了才送到，只能在这里连着发。 */
function askThreeTimes(): void {
  for (const [id, appLabel] of [["x1", "微信"], ["x2", "微信"], ["x3", "应用商店"]] as const) {
    askExternal("tab", { id, url: "weixin://dl/business/", appLabel, mainFrame: true, byUser: false }, (allow) => {
      answers.update((list) => [...list, `${id} ${allow ? "打开" : "不打开"}`]);
    });
  }
}

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <If when={browserAvailable()}>
        <Button label="打开网页" onPress={() => openInBrowser("https://example.com/files")} />
      </If>
      <Button label="连着要求三次" onPress={askThreeTimes} />
      <Text testID="answers">{answers().join("，")}</Text>
    </Page>
  ),
});
registerSheet("newTask", (props) => {
  const { capture } = props.params;
  const start = () => {
    if (capture !== undefined) settleCapture(capture.id, "created");
    props.sheet.onClose();
  };
  return (
    <Sheet {...props.sheet} title="新建下载" testID="new-task">
      <Each of={capture?.links ?? []} key={(link) => link.url}>
        {(link) => <Text>{`${link().fileName ?? "没有名字"} ${link().url}`}</Text>}
      </Each>
      <Button label="开始" onPress={start} />
    </Sheet>
  );
});
registerBrowser();

host.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));
void boot();
