// 测试用界面：真实的壳层加设备、配对与下发域。
import type { JSX } from "nsh";
import { registerRoute, registerSettingsPage, registerTab, router, UPDATE_PAGE } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";
import { register as registerPairing } from "../../../pairing";
import { register as registerRemote } from "../../../remote";
import { register } from "../..";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开切换" onPress={() => router.present({ name: "hosts" })} />
      <Button label="打开添加" onPress={() => router.present({ name: "addHost" })} />
      <Button label="打开 NAS" onPress={() => router.open({ name: "host", hostId: "nas" }, "devices")} />
      <Button label="打开工作站" onPress={() => router.open({ name: "host", hostId: "desk" }, "devices")} />
      <Button label="打开本机" onPress={() => router.open({ name: "host", hostId: "local" }, "devices")} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("settings", (props) => <Page title={`设置页 ${props.params.page}`} variant="pushed" />);
registerSettingsPage({
  id: UPDATE_PAGE,
  scope: "app",
  group: "system",
  title: () => "应用更新页",
  icon: "download",
  keywords: () => [],
  component: () => <Page title="应用更新页" variant="pushed" />,
});
register();
registerPairing();
registerRemote();

void boot();
