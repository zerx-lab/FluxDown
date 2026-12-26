// Webhook：下载事件发生时，由主机向你的服务发请求。列表写出每个目标最近一次的结果。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { ENDPOINTS_KEY, type EndpointSpec } from "../../../shared/webhooks";
import { reasonOf, router, usePageHost } from "../../../shell";
import { Button, EmptyState, Row, Section, Switch } from "../../../ui";
import { createEdits, type Edits } from "../../sync/data";
import { SettingItem } from "../app/focus";
import { HostSettingsPage } from "./rows";
import { deliveries, endpoints, eventNames, healthOf, writer } from "./webhooks";

const add = () => router.push({ name: "webhook", endpointId: null });

export function WebhooksPage(): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: (error) => reasonOf(error, host.name()) });
  return (
    <HostSettingsPage title={t("webhookNavTitle")}>
      <SettingItem id={ENDPOINTS_KEY}>
        <If
          when={endpoints(host).length > 0}
          else={
            <EmptyState
              icon="webhook"
              title={t("webhookEmptyTitle")}
              message={t("webhookEmptyDescSelfHosted")}
              actions={[{ label: t("webhookAddEndpoint"), disabled: host.data.readonly(), onPress: add }]}
            />
          }
        >
          <Section
            title={t("appWebhookTargets")}
            action={<Button variant="ghost" size="sm" icon="plus" label={t("webhookAddEndpoint")} disabled={host.data.readonly()} onPress={add} testID="webhook-add" />}
          >
            <Each of={endpoints(host)} key={(endpoint) => endpoint.id}>
              {(endpoint) => <EndpointRow endpoint={endpoint()} edits={edits} />}
            </Each>
          </Section>
        </If>
      </SettingItem>
      <DeliveriesSection />
      <Section>
        <Row
          title={t("pushNavTitle")}
          description={t("appWebhookCloudDesc")}
          icon="bell-ring"
          onPress={() => router.push({ name: "cloudPush" })}
          testID="webhook-cloud"
        />
      </Section>
    </HostSettingsPage>
  );
}

function EndpointRow(props: { endpoint: EndpointSpec; edits: Edits }): JSX.Element {
  const host = usePageHost();
  const id = () => props.endpoint.id;
  const health = () => healthOf(host, props.endpoint);
  const toggle = (on: boolean) => {
    const endpointId = untracked(id);
    void props.edits.set(endpointId, on, () => writer(host).setEndpointEnabled(endpointId, on));
  };
  return (
    <Row
      title={props.endpoint.name}
      titleLines={2}
      description={[eventNames(props.endpoint.events), health().failed ? "" : health().text].filter(Boolean).join("\n")}
      error={props.edits.error(id()) ?? (health().failed ? health().text : null)}
      accessory="none"
      control={
        <Switch
          checked={props.edits.value(id(), props.endpoint.enabled)}
          onChange={toggle}
          accessibilityLabel={t("appWebhookEnable", { name: props.endpoint.name })}
          disabled={host.data.readonly() || props.edits.busy(id())}
          testID={`webhook-toggle:${id()}`}
        />
      }
      onPress={() => router.push({ name: "webhook", endpointId: untracked(id) })}
      testID={`webhook:${id()}`}
    />
  );
}

function DeliveriesSection(): JSX.Element {
  const host = usePageHost();
  const edits = createEdits(host, { describe: (error) => reasonOf(error, host.name()) });
  const outcome = signal<string | null>(null);
  const simulate = () => {
    outcome.set(null);
    return edits.run("simulate", async () => {
      const { dispatched } = await host.rpc.daemon.webhook.simulate();
      outcome.set(dispatched === 0 ? t("webhookSimulateNoTarget") : t("webhookSimulateDispatched", { n: dispatched }));
    });
  };
  return (
    <Section title={t("webhookDeliveryLog")}>
      <Row
        title={t("appWebhookRecent")}
        description={t("webhookLogSubtitle")}
        icon="history"
        value={String(deliveries(host).length)}
        onPress={() => router.push({ name: "webhookLog", endpointId: null })}
        testID="webhook-log"
      />
      <If when={endpoints(host).length > 0}>
        <Row
          title={t("webhookLogSimulate")}
          description={outcome() ?? t("webhookLogSimulateHint")}
          icon="send"
          accessory="none"
          busy={edits.busy("simulate")}
          error={edits.error("simulate")}
          readOnly={host.data.readonly()}
          onPress={() => void simulate()}
          testID="webhook-simulate"
        />
      </If>
    </Section>
  );
}
