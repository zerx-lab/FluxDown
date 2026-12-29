// 变更记录：云端应用到这台主机的改动，能恢复的可以逐条撤销。
import type { JSX } from "nsh";
import { fmt, t, translate } from "../../i18n";
import type { SyncHistoryEntryDto } from "../../shared/protocol";
import { HISTORY_CHANGE_KEYS } from "../../shared/sync";
import { OfflineNotice, usePageActive } from "../../shell";
import { Banner, Button, EmptyState, Page, Row, Section, Skeleton } from "../../ui";
import { createEdits, type Edits, useSync } from "./data";
import { named } from "./labels";

export function HistoryPage(): JSX.Element {
  const active = usePageActive();
  const { host, history, syncing } = useSync();
  history.follow(() => active() && syncing());
  const edits = createEdits(host);
  const entries = () => named(history.data() ?? []);
  return (
    <Page title={t("syncHistory")} variant="pushed">
      <OfflineNotice />
      <If when={history.error()}>
        {(error) => (
          <Banner
            tone="error"
            title={t("appSyncHistoryFailed")}
            message={error()}
            actions={[{ label: t("mobileRetry"), disabled: host.data.readonly(), onPress: () => void history.reload() }]}
          />
        )}
      </If>
      <If when={history.data() === null && history.error() === null && syncing()}>
        <Skeleton height={240} />
      </If>
      <If when={entries().shown.length === 0 && (history.data() !== null || !syncing())}>
        <EmptyState icon="history" title={t("syncHistoryEmpty")} message={t("appSyncHistoryEmptyMessage", { host: host.name() })} />
      </If>
      <If when={entries().shown.length > 0}>
        <Section
          description={t("appSyncHistoryHint", { host: host.name() })}
          footer={entries().others > 0 ? t("appSyncOthers", { n: entries().others }) : undefined}
        >
          <Each of={entries().shown} key={({ item }) => item.id}>
            {(entry) => <EntryRow entry={entry().item} name={entry().name} edits={edits} />}
          </Each>
        </Section>
      </If>
    </Page>
  );
}

function EntryRow(props: { entry: SyncHistoryEntryDto; name: string; edits: Edits }): JSX.Element {
  const { host, history } = useSync();
  const detail = () =>
    [translate(HISTORY_CHANGE_KEYS[props.entry.change]), props.entry.deviceName, fmt.relative(props.entry.atUnixMs / 1000)]
      .filter(Boolean)
      .join(" · ");
  return (
    <Row
      title={props.name}
      description={detail()}
      error={props.edits.error(props.entry.id)}
      trailing={
        props.entry.revertible ? (
          <Button
            size="sm"
            variant="ghost"
            label={t("syncHistoryRevert")}
            busy={props.edits.busy(props.entry.id)}
            disabled={host.data.readonly() || (props.edits.pending() && !props.edits.busy(props.entry.id))}
            onPress={() => void props.edits.run(props.entry.id, () => host.rpc.agent.sync.revert({ id: props.entry.id })).then(() => history.reload())}
            testID={`sync-revert-${props.entry.id}`}
          />
        ) : undefined
      }
    />
  );
}
