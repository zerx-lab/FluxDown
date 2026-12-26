// 测试用界面：真实的壳层加账户域，含购买；根页只有几个入口。
import type { JSX } from "nsh";
import { registerRoute, registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";
import { register } from "../..";
import { registerPurchase } from "../../purchase";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开账户" onPress={() => router.open({ name: "account" })} />
      <Button label="打开登录" onPress={() => router.present({ name: "signIn" })} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
registerRoute("sync", () => <Page title="同步" variant="pushed" />);
register();
registerPurchase();
void boot();
