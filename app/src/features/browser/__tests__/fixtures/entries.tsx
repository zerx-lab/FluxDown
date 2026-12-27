// 测试用界面：真实的新建下载、订阅与任务详情，加上内置浏览器，核对它们之间的来回。
import { browserAvailable, openInBrowser, registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";
import { register as registerNewTask } from "../../../newtask";
import { register as registerRss } from "../../../rss";
import { register as registerTask } from "../../../task";
import { registerBrowser } from "../../register";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <If when={browserAvailable()}>
        <Button label="打开网页" onPress={() => openInBrowser("https://example.com/files")} />
      </If>
      <Button label="打开任务" onPress={() => router.open({ name: "task", taskId: "t-iso" })} />
    </Page>
  ),
});
registerNewTask();
registerRss();
registerTask();
registerBrowser();
void boot();
