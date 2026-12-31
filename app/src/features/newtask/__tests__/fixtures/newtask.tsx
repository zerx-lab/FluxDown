// 测试用界面：真实的壳层加新建下载，根页只有几个入口。
import type { JSX } from "nsh";
import { registerNewTaskNotice, registerRoute, registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page, Text } from "../../../../ui";
import { register as registerLinks } from "../../../p2p/import";
import { AudioNotice } from "../../../plugins/market/AudioNotice";
import { register } from "../..";
import { isJustCreated } from "../../created";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="带链接新建" onPress={() => router.present({ name: "newTask", text: "https://files.example/given.iso" })} />
      <Button label="粘贴新建" onPress={() => router.present({ name: "newTask", paste: true })} />
      <Button label="挑文件新建" onPress={() => router.present({ name: "newTask", source: "torrent" })} />
      <If when={isJustCreated("new-1")}>
        <Text>高亮新任务</Text>
      </If>
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerTab("rss", { page: () => <Page title="订阅页" /> });
registerRoute("task", (props) => <Page title={`任务 ${props.params.taskId}`} variant="pushed" />);
registerLinks();
registerNewTaskNotice(AudioNotice);
register();
void boot();
