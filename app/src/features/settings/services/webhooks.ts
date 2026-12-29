// 当前主机的 Webhook：端点列表、最近投递与测试。
import { fmt, t, translate } from "../../../i18n";
import type { QueueDto, WebhookDeliveryDto } from "../../../shared/protocol";
import {
  createEndpointsWriter,
  ENDPOINTS_KEY,
  type EndpointSpec,
  latestDelivery,
  NO_DELIVERIES,
  parseEndpoints,
  WEBHOOK_EVENTS,
} from "../../../shared/webhooks";
import { type ConfigListDeps, createConfigListPatcher } from "../../../shared/settings";
import type { PageHost } from "../../../shell";
import { labelOf } from "../../queues/text";

export const endpoints = (host: PageHost): EndpointSpec[] => parseEndpoints(host.settings.text(ENDPOINTS_KEY));

export const writer = (host: PageHost) => host.settings.writer(createEndpointsWriter);

/** 只把用户改过的字段写到主机此刻的端点上，其余保留别处的修改；已在别处删除的重新加回。 */
export function mergeEndpoint(original: EndpointSpec, mine: EndpointSpec, latest: EndpointSpec | undefined): EndpointSpec {
  if (latest === undefined) return mine;
  const changed = Object.entries(mine).filter(([field, value]) => JSON.stringify(value) !== JSON.stringify(original[field as keyof EndpointSpec]));
  return { ...latest, ...Object.fromEntries(changed) };
}

const createEndpointEditor = (deps: ConfigListDeps) => {
  const patch = createConfigListPatcher(deps, ENDPOINTS_KEY, parseEndpoints, (list) => JSON.stringify(list));
  return (original: EndpointSpec, mine: EndpointSpec) =>
    patch((list) => {
      const latest = list.find((entry) => entry.id === mine.id);
      const next = mergeEndpoint(original, mine, latest);
      return latest === undefined ? [...list, next] : list.map((entry) => (entry === latest ? next : entry));
    });
};

export const saveEndpoint = (host: PageHost, original: EndpointSpec, mine: EndpointSpec): Promise<void> => host.settings.writer(createEndpointEditor)(original, mine);

export const deliveries = (host: PageHost): readonly WebhookDeliveryDto[] => host.data.daemonField("webhookDeliveries") ?? NO_DELIVERIES;

/** 未知事件原样显示。 */
export function eventName(wire: string): string {
  const event = WEBHOOK_EVENTS.find((entry) => entry.wire === wire);
  return event === undefined ? wire : translate(event.labelKey);
}

export const eventNames = (wires: readonly string[]): string => wires.map(eventName).join(t("appWebhookJoin"));

export const queueName = (queueId: string, queues: readonly QueueDto[]): string => {
  const queue = queues.find((entry) => entry.queueId === queueId);
  // 端点引用的队列可能已被删除：照实写出它的编号。
  return queueId === "" ? t("webhookQueueAll") : queue === undefined ? queueId : labelOf(queue);
};

const since = (ms: number): string => fmt.relative(Math.floor(ms / 1000));

export const failureOf = (delivery: WebhookDeliveryDto): string => delivery.error || `HTTP ${delivery.statusCode}`;

export interface Health {
  text: string;
  failed: boolean;
}

/** 端点最近一次投递的结果。 */
export function healthOf(host: PageHost, endpoint: EndpointSpec): Health {
  if (!endpoint.enabled) return { text: t("webhookHealthDisabled"), failed: false };
  const latest = latestDelivery(deliveries(host), endpoint.id);
  if (latest === undefined) return { text: t("webhookHealthNone"), failed: false };
  return latest.success
    ? { text: t("webhookHealthOk", { time: since(latest.timestampMs) }), failed: false }
    : { text: t("webhookHealthFail", { detail: failureOf(latest) }), failed: true };
}

export const blankId = (): string => `wh_${Date.now()}`;

export const testEndpoint = (host: PageHost, draft: EndpointSpec) => host.rpc.daemon.webhook.test({ ...draft });
