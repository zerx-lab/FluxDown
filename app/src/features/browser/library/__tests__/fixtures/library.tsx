// 测试用界面：真实的浏览器与设置页；新建下载只显示收到的链接。
import { browserAvailable, openInBrowser, registerSheet, registerTab, router } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { Button, Page, Sheet, Text } from "../../../../../ui";
import * as settings from "../../../../settings";
import { registerBrowser } from "../../../register";
import { closeAllTabs, openTab } from "../../../tabs";
import { BROWSER_SETTINGS_PAGE } from "../..";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <If when={browserAvailable()}>
        <Button label="打开浏览器" onPress={() => openInBrowser()} />
        <Button label="打开网页" onPress={() => openInBrowser("https://example.com/files")} />
        <Button
          label="打开无痕"
          onPress={() => {
            openTab(null, { incognito: true });
            openInBrowser();
          }}
        />
        <Button label="关闭全部标签页" onPress={() => closeAllTabs()} />
        <Button
          label="关闭后马上打开"
          onPress={() => {
            closeAllTabs();
            openInBrowser("https://example.com/files");
          }}
        />
        <Button label="打开设置" onPress={() => router.open({ name: "settings", page: BROWSER_SETTINGS_PAGE })} />
      </If>
    </Page>
  ),
});
registerSheet("newTask", (props) => (
  <Sheet {...props.sheet} title="新建下载">
    <Text>{`收到 ${props.params.text ?? ""}`}</Text>
  </Sheet>
));
settings.register();
registerBrowser();

void boot();
