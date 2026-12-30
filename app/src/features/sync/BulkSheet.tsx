// 用一边整体覆盖另一边：先向主机要变更清单，看过之后才执行。
import type { JSX } from "nsh";
import { Haptics } from "nsh/mobile";
import { signal, untracked, View } from "nsh";
import { t, translate } from "../../i18n";
import type { SyncBulkPlanDto } from "../../shared/protocol";
import { BULK_ACTION_KEYS } from "../../shared/sync";
import type { SheetControl, Sheets } from "../../shell";
import { OfflineNotice, toast } from "../../shell";
import { Badge, Banner, Button, Card, Row, Sheet, Skeleton, Text } from "../../ui";
import { createEdits, useSync } from "./data";
import { named } from "./labels";

/** 清单最多逐条列出这么多，其余只写数量。 */
const LISTED = 100;

export function BulkSheet(props: { params: Sheets["syncBulk"]; sheet: SheetControl }): JSX.Element {
  const { mode } = untracked(() => props.params);
  const overwrite = mode === "overwriteCloud";
  // 清单与执行都用打开面板时的那台主机。
  const { host, scope } = useSync();
  const edits = createEdits(host, { open: () => props.sheet.open });
  const plan = signal<SyncBulkPlanDto | null>(null);
  const request = (dryRun: boolean) => host.rpc.agent.sync[mode]({ dryRun });
  const load = () => edits.load("load", async () => plan.set(await request(true)));
  void load();

  const changes = () => plan()?.changes ?? [];
  const list = () => named(changes());
  const rest = () => list().others + Math.max(0, list().shown.length - LISTED);
  const removals = () => changes().filter(({ action }) => action === "delete").length;

  const apply = async () => {
    const ok = await edits.run("apply", () => request(false));
    if (!ok) return;
    Haptics.notification("success");
    void scope.reload();
    props.sheet.onClose();
    toast.show({ tone: "success", text: t(overwrite ? "appSyncOverwritten" : "appSyncRestored", { host: host.name() }) });
  };

  return (
    <Sheet
      {...props.sheet}
      size="full"
      title={t(overwrite ? "syncOverwriteCloud" : "syncRestoreFromCloud")}
      description={t(overwrite ? "appSyncOverwriteDesc" : "appSyncRestoreDesc", { host: host.name() })}
      footer={
        <Button
          block
          variant="destructive"
          label={t(overwrite ? "appSyncOverwriteAction" : "appSyncRestoreAction", { n: changes().length })}
          busy={edits.busy("apply")}
          disabled={host.data.readonly() || changes().length === 0 || edits.busy("load")}
          onPress={() => void apply()}
          testID="sync-bulk-apply"
        />
      }
      testID="sync-bulk"
    >
      <OfflineNotice />
      <If when={edits.error("load")}>
        {(error) => (
          <Banner
            tone="error"
            title={t("appSyncPlanFailed")}
            message={error()}
            actions={[{ label: t("mobileRetry"), disabled: host.data.readonly(), onPress: () => void load() }]}
          />
        )}
      </If>
      <If when={edits.error("apply")}>{(error) => <Banner tone="error" title={t("appSyncApplyFailed")} message={error()} />}</If>
      <If when={plan() === null && edits.busy("load")}>
        <Skeleton height={240} />
      </If>
      <If when={plan() !== null && changes().length === 0}>
        <Text tone="muted">{t("syncBulkEmpty")}</Text>
      </If>
      <If when={removals() > 0}>
        <Banner tone="warning" title={t(overwrite ? "appSyncRemovesCloud" : "appSyncRemovesLocal", { n: removals() })} />
      </If>
      <If when={list().shown.length > 0}>
        <Card>
          <Each of={list().shown.slice(0, LISTED)} key={({ item }) => `${item.action}:${item.key}`}>
            {(entry) => (
              <Row
                title={entry().name}
                trailing={
                  <Badge label={translate(BULK_ACTION_KEYS[entry().item.action])} tone={entry().item.action === "delete" ? "error" : "neutral"} />
                }
              />
            )}
          </Each>
        </Card>
      </If>
      <If when={rest() > 0}>
        <View class="px-1">
          <Text variant="meta" tone="muted">
            {t("appSyncOthers", { n: rest() })}
          </Text>
        </View>
      </If>
    </Sheet>
  );
}
