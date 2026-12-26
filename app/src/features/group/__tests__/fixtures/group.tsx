// 测试用界面：根页只有进入任务组的入口，任务详情只显示编号。
import { registerRoute, registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session } from "../../../../store";
import { Button, Page } from "../../../../ui";
import { register } from "../..";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="打开组" onPress={() => router.open({ name: "group", groupId: "g-trip" })} />
      <Button label="打开成员" onPress={() => router.open({ name: "task", taskId: "t-group-3" })} />
      <Button label="换主机" onPress={() => void session.switchTo("nas")} />
    </Page>
  ),
});
registerRoute("task", (props) => (
  <Page title={`任务 ${props.params.taskId}`} variant="pushed">
    <Button label="所属任务组" onPress={() => router.push({ name: "group", groupId: "g-trip" })} />
  </Page>
));
register();

void boot();
