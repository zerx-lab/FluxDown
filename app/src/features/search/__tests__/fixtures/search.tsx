// 测试用界面：真实的壳层加搜索域，设置与动作各登记几项。
import type { JSX } from "nsh";
import { registerCommand, registerRoute, registerSettingsPage, registerTab, router, toast } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page, Text } from "../../../../ui";
import { register } from "../..";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开搜索" onPress={() => router.open({ name: "search" })} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("task", (props) => <Page title={`任务 ${props.params.taskId}`} variant="pushed" />);
registerRoute("settings", (props) => (
  <Page title={`设置 ${props.params.page}`} variant="pushed">
    <Text>{`定位 ${props.params.focus ?? "无"}`}</Text>
  </Page>
));
registerSettingsPage({
  id: "network",
  scope: "host",
  group: "network",
  title: () => "网络与代理",
  icon: "globe",
  keywords: () => [
    { text: "代理模式", focus: "proxy_mode" },
    { text: "socks", focus: "proxy_mode" },
    { text: "超时", focus: "timeout" },
  ],
  component: () => <Text>网络</Text>,
});
registerSettingsPage({
  id: "browser",
  scope: "app",
  group: "behavior",
  title: () => "浏览器接管",
  icon: "globe",
  keywords: () => [],
  available: () => "仅 Android 可用",
  component: () => <Text>浏览器</Text>,
});
registerSettingsPage({
  id: "api",
  scope: "host",
  group: "service",
  title: () => "接口服务",
  icon: "plug",
  keywords: () => [],
  available: () => "这台设备没有接口服务",
  instead: () => ({ page: "network", hint: (page) => `要联网，请用「${page}」` }),
  component: () => <Text>接口</Text>,
});
registerCommand({ id: "pause", title: () => "全部暂停", icon: "pause", keywords: () => ["停止"], run: () => toast.show({ text: "已执行暂停" }) });
registerCommand({
  id: "broken",
  title: () => "检查更新",
  icon: "refresh-cw",
  run: () => Promise.reject(new Error("没有网络")),
});
register();
void boot();
