// Webhook 投递记录：新的在前，点开看完整的请求与响应。主机最多留 1000 条，所以用虚拟列表。
import type { JSX } from "nsh";
import { computed, List, signal, untracked, View } from "nsh";
import { fmt, t } from "../../../i18n";
import type { WebhookDeliveryDto } from "../../../shared/protocol";
import { confirm, OfflineNotice, reasonOf, router, type SheetControl, type Sheets, usePageHost } from "../../../shell";
import { Banner, Card, EmptyState, Page, PAGE_COLUMN, PAGE_MARGIN, Row, Sheet, StatusDot, Text, usePageScroll } from "../../../ui";
import { createEdits } from "../../sync/data";
import { deliveries, eventName, failureOf } from "./webhooks";

export function WebhookLogPage(props: { params: { endpointId: string | null } }): JSX.Element {
  const host = usePageHost();
  const { endpointId } = untracked(() => props.params);
  const edits = createEdits(host, { describe: (error) => reasonOf(error, host.name()) });
  const rows = computed(() =>
    deliveries(host)
      .filter((entry) => endpointId === null || entry.endpointId === endpointId)
      .sort((a, b) => b.timestampMs - a.timestampMs),
  );
  const clear = async () => {
    const answer = await confirm({
      title: t("appWebhookClearTitle", { host: host.name() }),
      message: t("appWebhookClearMessage"),
      actions: [{ id: "clear", label: t("webhookLogClear"), destructive: true }],
    });
    if (answer !== null) await edits.run("clear", () => host.rpc.daemon.webhook.clearDeliveries());
  };
  return (
    <Page
      title={t("webhookDeliveryLog")}
      variant="pushed"
      scroll={false}
      actions={
        // 清空针对全部目标，只在完整记录里提供。
        endpointId === null && rows().length > 0
          ? [
              {
                id: "webhook-log-clear",
                icon: "trash-2",
                label: t("webhookLogClear"),
                busy: edits.busy("clear"),
                disabled: host.data.readonly(),
                onPress: () => void clear(),
              },
            ]
          : undefined
      }
    >
      <LogList rows={rows()} error={edits.error("clear")} />
    </Page>
  );
}

function LogList(props: { rows: readonly WebhookDeliveryDto[]; error: string | null }): JSX.Element {
  const page = usePageScroll(() => props.rows, (row) => row.deliveryId);
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={72}
      testID="webhook-deliveries"
      header={
        <>
          {page.header()}
          <View class={`gap-4 pt-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <OfflineNotice />
            <If when={props.error}>{(reason) => <Banner tone="error" title={t("appWebhookClearFailed")} message={reason()} />}</If>
          </View>
        </>
      }
      empty={<EmptyState icon="webhook" title={t("webhookLogEmpty")} message={t("appWebhookLogEmptyHint")} />}
    >
      {(row, index) => (
        <View class={PAGE_COLUMN}>
          <DeliveryRow delivery={row()} first={index() === 0} />
        </View>
      )}
    </List>
  );
}

function DeliveryRow(props: { delivery: WebhookDeliveryDto; first: boolean }): JSX.Element {
  const when = () => fmt.dateTime(Math.floor(props.delivery.timestampMs / 1000));
  return (
    <Row
      title={`${props.delivery.endpointName} · ${eventName(props.delivery.event)}`}
      titleLines={2}
      leading={<StatusDot status={props.delivery.success ? "success" : "error"} />}
      description={`${when()} · ${props.delivery.success ? t("appWebhookDelivered", { ms: props.delivery.latencyMs }) : t("webhookAttempts", { n: props.delivery.attempts })}`}
      error={props.delivery.success ? null : failureOf(props.delivery)}
      margin="page"
      separator={!props.first}
      onPress={() => router.present({ name: "webhookDelivery", deliveryId: untracked(() => props.delivery.deliveryId) })}
      testID={`webhook-delivery:${props.delivery.deliveryId}`}
    />
  );
}

export function DeliverySheet(props: { params: Sheets["webhookDelivery"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  // 看的时候可能被清空或挤出记录，留着打开时的这一份。
  const delivery = untracked(() => deliveries(host).find((entry) => entry.deliveryId === props.params.deliveryId));
  const shown = signal(delivery);
  return (
    <Sheet {...props.sheet} size="half" title={delivery?.endpointName ?? t("webhookDeliveryLog")} testID="webhook-delivery-sheet">
      <If when={shown()} else={<EmptyState icon="webhook" title={t("appWebhookGone")} />}>
        {(entry) => (
          <>
            <If when={!entry().success}>
              <Banner tone="error" title={failureOf(entry())} message={entry().statusCode >= 400 && entry().statusCode < 500 ? t("webhookLogHint4xx") : undefined} />
            </If>
            <Card>
              <Row title={t("webhookFieldEvents")} value={eventName(entry().event)} />
              <Row title="HTTP" value={entry().statusCode === 0 ? t("appWebhookNoResponse") : String(entry().statusCode)} />
              <Row title={t("appWebhookLatency")} value={`${entry().latencyMs} ms`} />
              <Row title={t("appWebhookTries")} value={String(entry().attempts)} />
            </Card>
            <Payload title={t("appWebhookRequest")} text={[entry().url, entry().requestHeaders, "", entry().requestBody].join("\n").trim()} />
            <Payload title={t("webhookLogResponse")} text={entry().responseBody} />
          </>
        )}
      </If>
    </Sheet>
  );
}

export function Payload(props: { title: string; text: string }): JSX.Element {
  return (
    <If when={props.text !== ""}>
      <View class="gap-2">
        <Text variant="meta" tone="muted" weight="medium">{props.title}</Text>
        <Card padding="md">
          <Text variant="caption" class="font-mono" selectable>{props.text}</Text>
        </Card>
      </View>
    </If>
  );
}
