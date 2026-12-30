// 测试用界面：根页列出要打开的任务，任务动作用真实的那一套。
import { View } from "nsh";
import { registerRoute, registerSheet, registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session } from "../../../../store";
import { Button, Page, Sheet, Text } from "../../../../ui";
import { registerTaskActions } from "../../../downloads/actions";
import { register } from "../..";

const TASKS = ["t-iso", "t-stream", "t-paused", "t-failed", "t-photo", "t-noext"];

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <View class="flex-row flex-wrap gap-2">
        <Each of={TASKS} key={(id) => id}>
          {(id) => <Button size="sm" label={`打开 ${id()}`} onPress={() => router.open({ name: "task", taskId: id() })} />}
        </Each>
        <Button size="sm" label="重命名文件" onPress={() => router.present({ name: "renameTask", taskId: "t-paused" })} />
        <Button size="sm" label="换主机" onPress={() => void session.switchTo("nas")} />
        <Button size="sm" label="叠一页" onPress={() => router.push({ name: "queues" })} />
      </View>
    </Page>
  ),
});
registerRoute("queues", () => (
  <Page title="叠在上面的页" variant="pushed">
    <Text>与任务无关</Text>
  </Page>
));
registerSheet("deleteTasks", (props) => <Sheet {...props.sheet} title="确认删除这些任务" />, { hostScoped: true });
registerTaskActions();
register();

void boot();
