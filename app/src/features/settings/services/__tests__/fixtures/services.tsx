// 测试用界面：真实的壳层加服务与维护域，根页只有各页的入口。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { launch } from "../../../../../bridge";
import { HostScoped, registerRoute, registerTab, router, settingsPage, settingsPages } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { session } from "../../../../../store";
import { Button, Page } from "../../../../../ui";
import { SettingsFocus } from "../../../app/focus";
import { register as registerComponents } from "../../../../plugins/components";
import { register } from "../..";

const PAGES = ["webhooks", "api", "maintenance"];

function Entry(): JSX.Element {
  const listing = signal(false);
  return (
    <Page title="入口">
      <Each of={PAGES}>
        {(page) => <Button label={`打开 ${page()}`} onPress={() => router.open({ name: "settings", page: page() })} />}
      </Each>
      <Button label="换到书房" onPress={() => void session.switchTo("nas")} />
      <Button label="换到工作站" onPress={() => void session.switchTo("desk")} />
      <Button label="列出搜索词" onPress={() => listing.set(true)} />
      <If when={listing()}>
        <Each of={settingsPages("host")} key={(entry) => entry.id}>
          {(entry) => (
            <Each of={entry().keywords()} key="index">
              {(word) => (
                <Button
                  label={[entry().id, word().text, word().focus ?? "", word().note ?? ""].join("|")}
                  onPress={() => router.open({ name: "settings", page: entry().id, focus: word().focus })}
                />
              )}
            </Each>
          )}
        </Each>
      </If>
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
// 与两个入口一致：只有完整版登记外部组件的说明。
if (launch.flavor === "full") registerComponents();
void boot();
