import { registerFeatures } from "../../../index";
import { registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";

registerFeatures();
registerTab("downloads", {
  page: () => <Page title="入口">
    <Button label="打开维护" onPress={() => router.open({ name: "settings", page: "maintenance" })} />
    <Button label="打开下载任务" onPress={() => router.open({ name: "task", taskId: "t-iso" })} />
  </Page>,
});
void boot();
