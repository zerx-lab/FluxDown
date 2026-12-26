// 测试用界面：真实的壳层加同步域，与商店版一样不含 BT / eD2K 的登记。
import type { JSX } from "nsh";
import { registerTab, router } from "../../../../shell";
import { boot } from "../../../../shell/boot";
import { Button, Page } from "../../../../ui";
import { register } from "../..";

function Entry(): JSX.Element {
  return (
    <Page title="入口">
      <Button label="打开同步" onPress={() => router.open({ name: "sync" })} />
      <Button label="打开推送" onPress={() => router.open({ name: "cloudPush" })} />
    </Page>
  );
}

registerTab("downloads", { page: Entry });
register();
void boot();
