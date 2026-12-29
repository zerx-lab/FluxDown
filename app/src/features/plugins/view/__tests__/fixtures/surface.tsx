// 测试用界面：下载页上有打开插件页面的按钮，插件界面走真实登记。
import { registerTab, router } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { Button, Page } from "../../../../../ui";
import { register } from "../../register";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="打开插件页" onPress={() => router.open({ name: "pluginView", identity: "a@x", view: "home" })} />
    </Page>
  ),
});
registerTab("rss", { page: () => <Page title="订阅页" /> });
register();

void boot();
