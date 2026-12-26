// 测试用界面：根页有进入浏览器的两个入口，新建下载只显示收到的内容。
import { boot } from "../../../../shell/boot";
import { browserAvailable, openInBrowser, registerSheet, registerTab } from "../../../../shell";
import { Button, Page, Sheet, Text } from "../../../../ui";
import { registerBrowser } from "../../register";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <If when={browserAvailable()}>
        <Button label="打开浏览器" onPress={() => openInBrowser()} />
        <Button label="打开网页" onPress={() => openInBrowser("https://example.com/files")} />
      </If>
    </Page>
  ),
});
registerSheet("newTask", (props) => (
  <Sheet {...props.sheet} title="新建下载">
    <Text>{`文件 ${props.params.capture?.links[0]?.fileName ?? ""}`}</Text>
    <Text>{`来源 ${props.params.capture?.referer ?? ""}`}</Text>
  </Sheet>
));
registerBrowser();

void boot();
