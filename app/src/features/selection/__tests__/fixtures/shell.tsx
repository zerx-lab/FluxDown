// 测试用界面：真实的壳层加本域登记的面板，首页能找回划走的请求。
import { registerTab, selections } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { session } from "../../../../store";
import { Button, Page, Text } from "../../../../ui";
import { register } from "../..";

registerTab("downloads", {
  page: () => (
    <Page title="下载页">
      <Button label="找回选择" onPress={() => selections.resume()} />
      <Text>{`主机 ${session.phase()}`}</Text>
    </Page>
  ),
});
register();

void boot();
