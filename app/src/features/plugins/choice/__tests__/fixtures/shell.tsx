// 测试用界面：真实的壳层加本域登记的选择面板。
import { registerTab } from "../../../../../shell";
import { boot } from "../../../../../shell/boot";
import { Page } from "../../../../../ui";
import { register } from "../../register";

registerTab("downloads", { page: () => <Page title="下载页" /> });
register();
void boot();
