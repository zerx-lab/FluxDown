// 当前主机的 Webhook、API 服务，以及「诊断与日志」里下载服务的一页。
import { t } from "../../../i18n";
import { ENDPOINTS_KEY } from "../../../shared/webhooks";
import { HostScoped, registerRoute, registerSettingsPage, registerSheet } from "../../../shell";
import type { NoParams } from "../../../shell/routes";
import { AddressSheet } from "./AddressSheet";
import { ApiPage } from "./ApiPage";
import { EndpointPage } from "./EndpointPage";
import { gatewayInstead, gatewayUnavailable } from "./gateway";
import { KeySheet } from "./KeySheet";
import { MaintenancePage } from "./MaintenancePage";
import { DeliverySheet, WebhookLogPage } from "./WebhookLogPage";
import { WebhooksPage } from "./WebhooksPage";

declare module "../../../shell/routes" {
  interface Routes {
    /** 编辑一个推送目标；null 为新增。 */
    webhook: { endpointId: string | null };
    /** 投递记录；null 为全部目标。 */
    webhookLog: { endpointId: string | null };
  }
  interface Sheets {
    apiAddress: NoParams;
    /** 属于打开它时的那台主机，换主机不受影响。 */
    apiKey: { hostId: string };
    webhookDelivery: { deliveryId: string };
  }
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSettingsPage({
    id: "webhooks",
    scope: "host",
    group: "system",
    order: 1,
    title: () => t("webhookNavTitle"),
    icon: "webhook",
    keywords: () => [
      { text: t("webhookAddEndpoint"), focus: ENDPOINTS_KEY },
      { text: t("webhookDeliveryLog") },
      { text: "ntfy, Bark, Telegram, Discord, Server酱" },
    ],
    component: WebhooksPage,
  });
  registerSettingsPage({
    id: "api",
    scope: "host",
    group: "system",
    order: 2,
    title: () => t("setPageApi"),
    icon: "plug",
    keywords: () => [
      { text: t("webAccessKey"), focus: "api.token" },
      { text: t("setApiServicePort"), focus: "api.port" },
      { text: t("setApiServiceJsonrpc"), focus: "api.jsonrpcEnabled" },
      { text: t("setApiServiceMcp"), focus: "api.mcpEnabled" },
      { text: t("setApiServiceApi"), focus: "api.apiEnabled" },
      { text: t("setApiServiceTakeover"), focus: "api.takeoverEnabled" },
      { text: t("setApiServiceCorsAllowAll"), focus: "api.corsEnabled" },
      { text: t("setApiServiceLanEnable"), focus: "api.lanEnabled" },
    ],
    available: gatewayUnavailable,
    instead: gatewayInstead,
    component: ApiPage,
  });
  registerSettingsPage({
    id: "maintenance",
    scope: "host",
    parent: "doctor",
    order: 1,
    title: () => t("appMaintenanceTitle"),
    icon: "life-buoy",
    keywords: () => [
      { text: t("logExport") },
      { text: t("setDiagnosticsLogLevel"), focus: "diagnostics.log_level" },
      { text: t("setLogMaxSize"), focus: "log_max_size_mb" },
      { text: t("setSecDiagnostics") },
    ],
    component: MaintenancePage,
  });
  registerRoute("webhook", (props) => <HostScoped>{() => <EndpointPage params={props.params} />}</HostScoped>);
  registerRoute("webhookLog", (props) => <HostScoped>{() => <WebhookLogPage params={props.params} />}</HostScoped>);
  registerSheet("apiAddress", AddressSheet, { hostScoped: true });
  registerSheet("apiKey", KeySheet);
  registerSheet("webhookDelivery", DeliverySheet, { hostScoped: true });
}
