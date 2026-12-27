// 测试用界面：按登记表逐段显示一个任务，每次只挂载一段。
import { host } from "nsh";
import { registerRoute, registerSheet, registerTab, router, taskNotes, taskSections, usePageState } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session, task } from "../../../../store";
import { Button, Page, Text } from "../../../../ui";
import { registerTaskActions } from "../../../downloads/actions";
import { LimitSheet } from "../../../task/sheets";
import { register } from "../../task";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="打开任务" onPress={() => router.open({ name: "task", taskId: "t-seed" })} />
    </Page>
  ),
});
registerRoute("task", (props) => {
  const shown = usePageState("section", () => "");
  return (
    <Page title="详情" variant="pushed">
      <If when={task(props.params.taskId)}>
        {(owner) => (
          <>
            <Text>{`补充：${taskNotes(owner()).join("；")}`}</Text>
            <Each of={taskSections().filter((section) => section.visible(owner()))} key={(section) => section.id}>
              {(section) => <Button label={`分段 ${section().title()}`} onPress={() => shown.set(section().id)} />}
            </Each>
          </>
        )}
      </If>
      <Each of={taskSections().filter((section) => section.id === shown())} key={(section) => section.id}>
        {(section) => {
          const Section = section().component;
          return <Section taskId={props.params.taskId} />;
        }}
      </Each>
    </Page>
  );
});
registerSheet("taskLimit", LimitSheet, { hostScoped: true });
registerTaskActions();
register();
// 面板盖着页面时按不到页面上的按钮，换主机由测试发来。
host.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));

void boot();
