// 测试用界面：真实的壳层加主机设置域，根页有各页的入口、换主机的按钮与全部搜索词。
import type { JSX } from "nsh";
import { signal } from "nsh";
import { registerRoute, registerTab, router, settingsPages } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { session } from "../../../../../store";
import { Button, Page } from "../../../../../ui";
import { register } from "../..";
import { register as registerSettings } from "../../..";

const PAGES = [
  "tasks",
  "files",
  "categories",
  "speed",
  "boost",
  "proxy",
  "proxyServer",
  "proxyRules",
  "proxyProtocols",
  "sites",
  "siteUa",
  "siteAuth",
  "siteHeaders",
];

function Entry(): JSX.Element {
  const listing = signal(false);
  return (
    <Page title="入口">
      <Each of={PAGES}>
        {(page) => <Button label={`打开 ${page()}`} onPress={() => router.open({ name: "settings", page: page() })} />}
      </Each>
      <Button label="换到本机" onPress={() => void session.switchTo("local")} />
      <Button label="列出搜索词" onPress={() => listing.set(true)} />
      <If when={listing()}>
        <Each of={settingsPages()} key={(entry) => entry.id}>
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
registerRoute("queues", () => <Page title="队列页" variant="pushed" />);
registerSettings();
register();
void boot();
