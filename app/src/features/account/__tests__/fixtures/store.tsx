// 测试用界面：商店版的账户域，没有登记购买。
import type { JSX } from "nsh";
import { registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";
import { register } from "../..";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开账户" onPress={() => router.open({ name: "account" })} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
register();
void boot();
