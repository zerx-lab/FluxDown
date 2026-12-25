// 完整版入口：Android、iOS 侧载版与开发运行。
import { registerPurchase } from "./src/features/account/purchase";
import { registerBrowser } from "./src/features/browser/register";
import { registerP2p } from "./src/features/p2p";
import { registerPlugins } from "./src/features/plugins";
import { start } from "./src/shell/start";

registerP2p();
registerPlugins();
registerPurchase();
registerBrowser();
void start();
