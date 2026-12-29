// 测试用界面：真实的壳层加新建下载，并登记本域的文件清单与选择面板。
import type { JSX } from "nsh";
import { registerRoute, registerTab } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { Page, Text } from "../../../../../ui";
import { register as registerNewTask } from "../../../../newtask";
import { register } from "../../register";

const Entry = (): JSX.Element => (
  <Page title="入口">
    <Text>下载页</Text>
  </Page>
);

registerTab("downloads", { page: Entry });
registerRoute("task", (props) => <Page title={`任务 ${props.params.taskId}`} variant="pushed" />);
registerNewTask();
register();
void boot();
