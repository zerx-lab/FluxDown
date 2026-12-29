// 测试用界面：真实的壳层加插件管理域，根页只有「插件」页的入口。
import type { JSX } from "nsh";
import { host, untracked } from "nsh";
import { registerRoute, registerTab, router, settingsPage } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { Button, Page } from "../../../../../ui";
import { SettingsFocus } from "../../../../settings/app/focus";
import { HostSettings } from "../../../../settings/HostSettings";
import { register } from "../..";
import { register as registerMarket } from "../../../market";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开插件" onPress={() => router.open({ name: "settings", page: "plugins" })} />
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
    <HostSettings title={entry.title()}>
      {() => (
        <SettingsFocus focus={props.params.focus}>
          <Content focus={props.params.focus} />
        </SettingsFocus>
      )}
    </HostSettings>
  );
});
register();
registerMarket();
host.on("test.consent", (identity) => router.present({ name: "pluginConsent", identity: String(identity) }));
void boot();
