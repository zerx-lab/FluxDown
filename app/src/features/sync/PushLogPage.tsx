// 云端投递记录：快照带着最新一页并实时更新，更早的按需再取。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t, translate } from "../../i18n";
import type { CloudNotifyDeliveryDto } from "../../shared/protocol";
import { type DeliveryTone, deliveryView, mergeDeliveries, nextDeliveriesCursor, visibleDeliveries } from "../../shared/webhooks";
import { OfflineNotice, usePageHost } from "../../shell";
import { Badge, type BadgeTone, Banner, Button, EmptyState, Page, Row, Section } from "../../ui";
import { accountId, createEdits } from "./data";
import { eventName, pushErrorText, pushState, timeAgo } from "./push";

const PAGE_SIZE = 50;

interface Earlier {
  account: string;
  items: readonly CloudNotifyDeliveryDto[];
  cursor: string | null;
}

export function PushLogPage(): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: pushErrorText(host) });
  const loaded = signal<Earlier | null>(null);
  // 换了账号，之前追加的记录不再适用。
  const earlier = () => {
    const value = loaded();
    return value !== null && value.account === accountId(host) ? value : null;
  };
  const items = () => visibleDeliveries(pushState(host).recentDeliveries ?? [], earlier()?.items ?? []);
  const cursor = () => nextDeliveriesCursor(pushState(host).recentNextCursor, earlier());

  const more = () =>
    edits.load("more", async () => {
      const [before, account] = untracked(() => [cursor(), accountId(host)] as const);
      if (before === null || account === null) return;
      const page = await host.rpc.agent.cloudNotify.deliveries({ limit: PAGE_SIZE, before });
      const previous = untracked(earlier)?.items ?? [];
      loaded.set({ account, items: mergeDeliveries(previous, page.items), cursor: page.nextCursor ?? null });
    });

  return (
    <Page title={t("cloudNotifyLogTitle")} variant="pushed">
      <OfflineNotice />
      <If when={items().length > 0} else={<EmptyState icon="bell-ring" title={t("cloudNotifyLogEmpty")} message={t("appPushLogEmptyMessage")} />}>
        <Section description={t("cloudNotifyLogSubtitle")}>
          <Each of={items()} key={(item) => item.id}>
            {(item) => <DeliveryRow delivery={item()} />}
          </Each>
        </Section>
        <If when={edits.error("more")}>{(error) => <Banner tone="error" title={t("appPushLogFailed")} message={error()} />}</If>
        <If when={cursor() !== null}>
          <View class="items-center">
            <Button
              variant="secondary"
              label={t("cloudNotifyLogMore")}
              busy={edits.busy("more")}
              disabled={host.data.readonly()}
              onPress={() => void more()}
              testID="push-log-more"
            />
          </View>
        </If>
      </If>
    </Page>
  );
}

const TONES: Readonly<Record<DeliveryTone, BadgeTone>> = {
  muted: "neutral",
  success: "success",
  destructive: "error",
  warning: "warning",
};

function DeliveryRow(props: { delivery: CloudNotifyDeliveryDto }): JSX.Element {
  const view = () => deliveryView(props.delivery);
  const detail = () => {
    const { event, channelName, deviceName, createdAt, attempts, maxAttempts } = props.delivery;
    const target = t("cloudNotifyLogTarget", { channel: channelName, device: deviceName });
    const retry = view().showRetry ? t("cloudNotifyLogRetry", { n: attempts, max: maxAttempts }) : "";
    return [eventName(event), target, timeAgo(createdAt), retry].filter(Boolean).join(" · ");
  };
  return (
    <Row
      title={props.delivery.title || eventName(props.delivery.event)}
      titleLines={2}
      description={detail()}
      error={props.delivery.error}
      trailing={<Badge label={translate(view().statusKey)} tone={TONES[view().tone]} />}
    />
  );
}
