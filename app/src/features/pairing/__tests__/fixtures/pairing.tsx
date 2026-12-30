// 测试用界面：真实的壳层加配对与设备域。
import { host, type JSX } from "nsh";
import { registerRoute, registerSettingsPage, registerTab, router, UPDATE_PAGE } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session } from "../../../../store";
import { Button, Page, Section } from "../../../../ui";
import { register as registerRemote } from "../../../remote";
import { register } from "../..";
import { PendingHostRows } from "../../pending";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开配对" onPress={() => router.present({ name: "pairing" })} />
      <Button
        label="重新连接主机"
        onPress={() => router.present({ name: "pairing", fingerprint: "7f3a91c2", address: "http://192.168.1.50:17800" })}
      />
      <Button label="打开云设备" onPress={() => router.open({ name: "device", target: "cloud:pc" })} />
      <Button label="打开直连设备" onPress={() => router.open({ name: "device", target: "link:7f3a91c2" })} />
      <Section title="未完成">
        <PendingHostRows />
      </Section>
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("host", (props) => <Page title={`主机页 ${props.params.hostId}`} variant="pushed" />);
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
registerRemote();
// 面板盖着页面时按不到页面上的按钮，换主机由测试发来。
host.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));
void boot();
