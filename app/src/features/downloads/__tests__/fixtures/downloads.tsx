// 测试用界面：真实的下载标签；其他域的页面与面板只显示自己的名称和参数。
import { host } from "nsh";
import { launch } from "../../../../bridge";
import { commandEntries, registerRoute, registerSelection, registerSheet } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session } from "../../../../store";
import { Page, Sheet } from "../../../../ui";
import { highlightCreated } from "../../../newtask/created";
import { register as registerP2pTasks } from "../../../p2p/task";
import { register as registerPluginTasks } from "../../../plugins/task";
import { register } from "../..";

for (const name of ["task", "group", "queues", "search", "device"] as const) {
  registerRoute(name, (props) => <Page title={`${name} ${JSON.stringify(props.params)}`} variant="pushed" />);
}
for (const name of ["newTask", "addHost", "moveToQueue"] as const) {
  registerSheet(name, (props) => <Sheet {...props.sheet} title={`${name} ${JSON.stringify(props.params)}`} />);
}
registerSelection({
  type: "hls",
  component: (props) => <Sheet {...props.sheet} title={`选择 ${props.requests.map(({ taskId }) => taskId).join()}`} />,
});
register();
// 与两个入口一致：只有完整版登记 BT / eD2K 与插件。
if (launch.flavor === "full") {
  registerP2pTasks();
  registerPluginTasks();
}
// 搜索里的动作；搜索页本身属于别的域。
host.on("test.command", (id) => void commandEntries().find((entry) => entry.id === id)?.run());
// 新建面板收起后的那一步；面板本身属于别的域。
host.on("test.created", (taskIds) => highlightCreated(taskIds as string[]));
host.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));

void boot();
