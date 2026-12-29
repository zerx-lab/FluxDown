// 测试用界面：真实的壳层加订阅域。先停在下载标签，才能看到订阅角标。
import type { JSX } from "nsh";
import { registerRoute, registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";
import { register } from "../..";
import { register as registerFeeds } from "../../../plugins/feeds";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开订阅页" onPress={() => router.setTab("rss")} />
      <Button label="打开源" onPress={() => router.open({ name: "rssSource", sourceId: "a" }, "rss")} />
      <Button label="打开规则" onPress={() => router.open({ name: "rssRules", sourceId: "a" }, "rss")} />
      <Button label="添加源" onPress={() => router.present({ name: "addRssSource" })} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("task", (props) => <Page title={`任务 ${props.params.taskId}`} variant="pushed" />);
register();
registerFeeds();
void boot();
