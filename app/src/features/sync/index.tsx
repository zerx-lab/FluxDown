// 云同步与云端推送。各页随主机重建，面板在换主机时关闭：动作只落到打开它的那台主机上。
import type { JSX } from "nsh";
import { t } from "../../i18n";
import type { SyncPendingDto } from "../../shared/protocol";
import { HostScoped, registerCommand, registerRoute, registerSheet, router } from "../../shell";
import type { NoParams } from "../../shell/routes";
import { BulkSheet } from "./BulkSheet";
import { ChannelSheet } from "./ChannelSheet";
import { FillSheet } from "./FillSheet";
import { GroupPage } from "./GroupPage";
import { HistoryPage } from "./HistoryPage";
import { registerCommonGroups } from "./labels";
import { PendingPage } from "./PendingPage";
import { PreferSheet } from "./PreferSheet";
import { PushLogPage } from "./PushLogPage";
import { PushPage } from "./PushPage";
import { SyncPage } from "./SyncPage";
import { TelegramSheet } from "./TelegramSheet";

declare module "../../shell/routes" {
  interface Routes {
    /** 一组同步项；`groupId` 是 `SyncScopeGroupDto.id`。 */
    syncGroup: { groupId: string };
    syncPending: NoParams;
    syncHistory: NoParams;
    cloudPush: NoParams;
    pushLog: NoParams;
  }
  interface Sheets {
    /** 恢复同步 `keys` 之前选择以哪边为准。 */
    syncPrefer: { keys: readonly string[] };
    syncBulk: { mode: "overwriteCloud" | "restoreFromCloud" };
    syncFill: { item: SyncPendingDto };
    /** 编辑一个通知渠道；`channelId` 为 null 时新建。 */
    pushChannel: { kind: string; channelId: string | null };
    pushTelegram: NoParams;
  }
}

const scoped =
  <P extends object>(Page: (props: P) => JSX.Element) =>
  (props: P): JSX.Element => <HostScoped>{() => <Page {...props} />}</HostScoped>;

const OF_HOST = { hostScoped: true } as const;

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerCommonGroups();
  registerRoute("sync", scoped(SyncPage));
  registerRoute("syncGroup", scoped(GroupPage));
  registerRoute("syncPending", scoped(PendingPage));
  registerRoute("syncHistory", scoped(HistoryPage));
  registerRoute("cloudPush", scoped(PushPage));
  registerRoute("pushLog", scoped(PushLogPage));
  registerSheet("syncPrefer", PreferSheet, OF_HOST);
  registerSheet("syncBulk", BulkSheet, OF_HOST);
  registerSheet("syncFill", FillSheet, OF_HOST);
  registerSheet("pushChannel", ChannelSheet, OF_HOST);
  registerSheet("pushTelegram", TelegramSheet, OF_HOST);
  registerCommand({
    id: "sync.open",
    title: () => t("cloudSyncTitle"),
    icon: "cloud",
    keywords: () => t("appSyncAliases").split(","),
    run: () => router.push({ name: "sync" }),
  });
  registerCommand({
    id: "push.open",
    title: () => t("pushNavTitle"),
    icon: "bell-ring",
    keywords: () => t("appPushAliases").split(","),
    run: () => router.push({ name: "cloudPush" }),
  });
}
