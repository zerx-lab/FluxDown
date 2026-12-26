// 测试用界面：真实的壳层、设置首页与全部设置页；别的域用占位页。
import { host as shellHost, signal } from "nsh";
import { launch } from "../../../../../bridge";
import { registerRoute, registerSettingsPage, registerSheet, registerTab, router, settingsPages } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { session } from "../../../../../store";
import { Button, Page, Sheet, Text } from "../../../../../ui";
import { register as registerLinkHandlers } from "../../../../p2p/linkHandlers";
import * as settings from "../../..";
import * as host from "../../../host";
import * as services from "../../../services";
import * as app from "../..";

/** 启动后才知道系统有没有的能力。 */
const supported = signal(false);
const listing = signal(false);

/** 搜索能定位到的全部条目；几个搜索词指向同一项时只列一次。 */
const targets = () =>
  settingsPages().filter(({ scope }) => scope === "app").flatMap((entry) =>
    [...new Set(entry.keywords().flatMap(({ focus }) => focus ?? []))].map((focus) => ({ page: entry.id, focus })),
  );

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="切换能力" onPress={() => supported.update((value) => !value)} />
      <Button label="换到书房" onPress={() => void session.switchTo("nas")} />
      <Button label="列出搜索词" onPress={() => listing.set(true)} />
      <If when={listing()}>
        <Each of={targets()} key={({ page, focus }) => `${page}|${focus}`}>
          {(target) => (
            <Button
              label={`${target().page}|${target().focus}`}
              onPress={() => router.open({ name: "settings", ...target() })}
            />
          )}
        </Each>
      </If>
    </Page>
  ),
});
registerSettingsPage({
  id: "late",
  scope: "app",
  group: "system",
  title: () => "晚到的能力",
  icon: "globe",
  keywords: () => [],
  shown: supported,
  component: () => <Page title="晚到的能力" variant="pushed" />,
});
registerRoute("search", (props) => <Page title={`全局搜索 ${props.params.query ?? ""}`} variant="pushed" />);
registerSheet("signIn", (props) => (
  <Sheet {...props.sheet} title="登录面板">
    <Text>登录</Text>
  </Sheet>
));
// 切换在后台完成：不经过点按，正在输入的框不会失焦。
shellHost.on("test.switchHost", (hostId) => void session.switchTo(String(hostId)));
for (const domain of [settings, app, host, services]) domain.register();
// 与两个入口一致：只有完整版检查 magnet、ed2k 链接与种子文件由谁打开。
if (launch.flavor === "full") registerLinkHandlers();
void boot();
