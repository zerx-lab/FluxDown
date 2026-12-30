// 防吸血：标记的文字与处置动作。
import { fmt, t, translate } from "../../../i18n";
import type { PeerRow } from "../../../shared/downloads";
import type { BtGuardEntryDto, BtGuardEventDto } from "../../../shared/protocol";
import {
  banClientDraft,
  CLIENT_RULES_KEY,
  createClientRulesWriter,
  EVIDENCE_FACT_KEYS,
  evidenceFacts,
  evidenceQueries,
  hasSameMatcher,
  parseClientRules,
  peerCommandParams,
  type PeerGuardCommand,
  type PeerGuardView,
} from "../../../shared/settings";
import { confirm, reasonOf, toast } from "../../../shell";
import { hosts, session } from "../../../store";

const EVENT_ROWS = 20;

/** 枚举值对应的词条；新主机带来的未知取值原样显示。 */
export function enumText(prefix: string, value: string): string {
  const key = prefix + value.replace(/(^|_)([a-z])/g, (_, __, letter: string) => letter.toUpperCase());
  const text = translate(key);
  return text === key ? value : text;
}

export function actionText(view: PeerGuardView): string {
  const action = enumText("btGuardAction", view.action);
  return view.observeOnly ? t("btGuardPeerObserved", { action }) : action;
}

/** 行内的标记：先写处置，没有处置时写嫌疑。 */
export const flagText = (view: PeerGuardView): string =>
  view.action === "allow"
    ? `${t("btGuardPeerSuspicion")} ${enumText("btGuardSuspicion", view.suspicion)}`
    : actionText(view);

/** `report` 收到没有成功的原因，由调用处写在行内。 */
export async function runCommand(group: string, command: PeerGuardCommand, report: (reason: string) => void): Promise<boolean> {
  const host = hosts.name(session.hostId());
  try {
    await session.rpc.daemon.bt.guard.entries.add(peerCommandParams(group, command));
  } catch (error) {
    report(reasonOf(error, host));
    return false;
  }
  const done = { ban: "btGuardPeerBanned", throttle: "btGuardPeerThrottled", allow: "btGuardPeerAllowed" } as const;
  toast.show({ text: t(done[command.kind], { group }) });
  return true;
}

/** 按客户端名称封禁：影响这台主机的全部任务，先确认。 */
export async function banClient(peer: Pick<PeerRow, "client">, report: (reason: string) => void): Promise<boolean> {
  // 确认期间可能换了主机：规则只写进确认框上写的那一台。
  const { hostId, settings } = session.current();
  const host = hosts.name(hostId);
  const rules = parseClientRules(settings.text(CLIENT_RULES_KEY));
  const draft = banClientDraft(rules, peer.client);
  if (draft === null) return false;
  if (hasSameMatcher(rules, draft.field, draft.op, draft.value)) {
    toast.show({ text: t("appPeerBanClientExists", { client: draft.value }) });
    return true;
  }
  const choice = await confirm({
    title: t("appPeerBanClientTitle", { client: draft.value }),
    message: t("appPeerBanClientMessage", { client: draft.value, host }),
    actions: [{ id: "ban", label: t("appPeerBanClientAction"), destructive: true }],
  });
  if (choice === null) return false;
  try {
    await settings.writer(createClientRulesWriter).upsertClientRule(draft, true);
  } catch (error) {
    report(reasonOf(error, host));
    return false;
  }
  toast.show({ text: t("appPeerBanClientDone", { client: draft.value }) });
  return true;
}

export interface Evidence {
  id: string;
  title: string;
  detail: string;
}

const facts = (evidence: BtGuardEntryDto["evidence"]): string[] =>
  evidenceFacts(evidence, fmt.bytes).map((fact) => `${translate(EVIDENCE_FACT_KEYS[fact.id])} ${fact.value}`);

const entryEvidence = (entry: BtGuardEntryDto): Evidence => ({
  id: `entry-${entry.id}`,
  title: [entry.cidr, enumText("btGuardAction", entry.action), enumText("btGuardLayer", entry.layer)].join(" · "),
  detail: [entry.rule ? enumText("btGuardRule", entry.rule) : "", entry.reason ?? "", ...facts(entry.evidence)]
    .filter((part) => part !== "")
    .join("\n"),
});

const eventEvidence = (event: BtGuardEventDto): Evidence => ({
  id: `event-${event.id}`,
  title: [enumText("btGuardEventKind", event.kind), event.rule ? enumText("btGuardRule", event.rule) : ""]
    .filter((part) => part !== "")
    .join(" · "),
  detail: [fmt.dateTime(event.at), ...facts(event.detail)].join("\n"),
});

/** 覆盖这个 IP 组的名单条目与最近事件。 */
export async function loadEvidence(group: string): Promise<{ entries: Evidence[]; events: Evidence[] }> {
  const queries = evidenceQueries(group, EVENT_ROWS);
  const { entries, events } = session.rpc.daemon.bt.guard;
  const [listed, happened] = await Promise.all([entries.list(queries.entries), events.list(queries.events)]);
  return { entries: listed.items.map(entryEvidence), events: happened.items.map(eventEvidence) };
}
