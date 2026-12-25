// 设备首页、主机切换与主机更新。
import { t } from "../../i18n";
import { registerCommand, registerRoute, registerSheet, registerTab, router } from "../../shell";
import { AddHostSheet } from "./AddHostSheet";
import { DevicesPage } from "./DevicesPage";
import { EditHostSheet } from "./EditHostSheet";
import { HostPage } from "./HostPage";
import { HostsSheet } from "./HostsSheet";
import { RenameHostSheet } from "./RenameHostSheet";
import type { Entered } from "./saving";

export { type HostLink, useHostLink } from "./link";
export { type Phone, usePhone } from "./phone";

declare module "../../shell/routes" {
  interface Sheets {
    /** 修改地址与访问密钥。`retry`：上次没改成时填的内容，带回来接着改。 */
    editHost: { hostId: string; retry?: Entered };
    renameHost: { hostId: string };
  }
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerTab("devices", {
    page: DevicesPage,
    create: { title: () => t("addDeviceEntry"), run: () => router.present({ name: "addHost" }) },
  });
  registerRoute("host", HostPage);
  registerSheet("hosts", HostsSheet);
  registerSheet("addHost", AddHostSheet);
  registerSheet("editHost", EditHostSheet);
  registerSheet("renameHost", RenameHostSheet);
  registerCommand({
    id: "add-host",
    title: () => t("mobileHostAdd"),
    icon: "plus",
    keywords: () => t("appHostCommandAdd").split(","),
    run: () => router.present({ name: "addHost", purpose: "manage" }),
  });
  registerCommand({
    id: "switch-host",
    title: () => t("mobileHostSwitchTitle"),
    icon: "server",
    keywords: () => t("appHostCommandSwitch").split(","),
    run: () => router.present({ name: "hosts" }),
  });
}
