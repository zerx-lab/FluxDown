// 测试用界面：真实的壳层加插件市场域，根页只有各页的入口与换主机。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { HostScoped, registerRoute, registerTab, router, settingsPage } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { session } from "../../../../../store";
import { Button, Page } from "../../../../../ui";
import { SettingsFocus } from "../../../../settings/app/focus";
import { register } from "../..";

const PAGES = ["pluginMarket", "pluginSites", "pluginComponents"];

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Each of={PAGES}>
        {(page) => <Button label={`打开 ${page()}`} onPress={() => router.open({ name: "settings", page: page() })} />}
      </Each>
      <Button label="换到书房" onPress={() => void session.switchTo("nas")} />
      <Button label="换到工作站" onPress={() => void session.switchTo("desk")} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("settings", (props) => {
  const entry = untracked(() => settingsPage(props.params.page));
  if (entry === undefined) return <Page title="没有这一页" variant="pushed" />;
  const reason = untracked(() => entry.available?.() ?? null);
  if (reason !== null) return <Page title={reason} variant="pushed" />;
  const Content = entry.component;
  return (
    <HostScoped>
      {() => (
        <SettingsFocus focus={props.params.focus}>
          <Content focus={props.params.focus} />
        </SettingsFocus>
      )}
    </HostScoped>
  );
});
register();
void boot();