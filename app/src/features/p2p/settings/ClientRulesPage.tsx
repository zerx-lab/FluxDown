// 客户端规则：自上而下匹配，先命中的生效，所以可以拖动排序。云端下发的只读。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import type { BtGuardClientRuleDto } from "../../../shared/protocol";
import { type ClientRule, CLIENT_RULES_KEY, createClientRulesWriter, encodeClientRules, MAX_CLIENT_RULES, parseClientRules } from "../../../shared/settings";
import { confirm, reasonOf, router, usePageHost } from "../../../shell";
import { ActionMenu, Banner, EmptyState, IconButton, ReorderList, Row, Section } from "../../../ui";
import { HostSettingsPage } from "../../settings/services/rows";
import { saveError } from "../../settings/services/text";
import { enumText } from "../task/guard";
import { usePoll } from "../task/poll";

const STATE_POLL_MS = 15_000;
const CLOUD_PAGE = 20;

export const ruleTitle = (rule: Pick<ClientRule, "field" | "op" | "value">): string =>
  `${enumText("btGuardClientRuleField", rule.field === "peerIdPrefix" ? "peerId" : rule.field)} ${enumText("btGuardClientRuleOp", rule.op)} ${rule.value}`;

export function ruleDetail(rule: BtGuardClientRuleDto): string {
  const action = enumText("btGuardClientRuleAction", rule.action);
  const parts = [action, enumText("btGuardClientRuleWhen", rule.when)];
  if (rule.action === "ban") parts.push(t("btGuardDurationM", { n: rule.banMinutes }));
  if (rule.reason) parts.push(rule.reason);
  return parts.join(" · ");
}

export function ClientRulesPage(): JSX.Element {
  const host = usePageHost();
  const rules = () => parseClientRules(host.settings.text(CLIENT_RULES_KEY));
  const failure = signal<string | null>(null);
  const full = () => rules().length >= MAX_CLIENT_RULES;
  const state = usePoll(() => host.hostId, () => host.rpc.daemon.bt.guard.state(), STATE_POLL_MS);

  const reorder = (items: readonly ClientRule[]) => {
    failure.set(null);
    void host.settings.set(CLIENT_RULES_KEY, encodeClientRules(items));
  };
  const remove = async (rule: ClientRule) => {
    const answer = await confirm({
      title: t("appGuardRuleDeleteTitle", { rule: ruleTitle(rule) }),
      message: t("appGuardRuleDeleteMessage", { host: host.name() }),
      actions: [{ id: "delete", label: t("btGuardClientRuleDelete"), destructive: true }],
    });
    if (answer === null) return;
    failure.set(null);
    try {
      await host.settings.writer(createClientRulesWriter).removeClientRule(rule.id);
      Haptics.notification("success");
    } catch (error) {
      failure.set(reasonOf(error, host.name()));
      Haptics.notification("error");
    }
  };
  const edit = (ruleId: string | null) => router.present({ name: "guardClientRule", ruleId });
  const problem = () => failure() ?? saveError(host, CLIENT_RULES_KEY);

  return (
    <HostSettingsPage
      title={t("btGuardClientRules")}
      actions={[
        { id: "guard-rule-add", icon: "plus", label: t("btGuardClientRuleAdd"), disabled: host.data.readonly() || full(), onPress: () => edit(null) },
      ]}
    >
      <If when={problem()}>{(text) => <Banner tone="error" title={t("appBtSaveFailed")} message={text()} />}</If>
      <If
        when={rules().length > 0}
        else={
          <EmptyState
            icon="shield-check"
            title={t("btGuardClientRulesEmpty")}
            message={t("btGuardClientRulesDesc")}
            actions={[{ label: t("btGuardClientRuleAdd"), disabled: host.data.readonly(), onPress: () => edit(null) }]}
          />
        }
      >
        <Section
          description={t("btGuardClientRulesDesc")}
          footer={full() ? t("appGuardRuleLimit", { n: MAX_CLIENT_RULES }) : undefined}
        >
          <ReorderList items={rules()} keyOf={(rule) => rule.id} labelOf={ruleTitle} onReorder={reorder} disabled={host.data.readonly()}>
            {(rule) => (
              <Row
                title={ruleTitle(rule())}
                description={ruleDetail(rule())}
                onPress={() => edit(untracked(rule).id)}
                accessory="none"
                readOnly={host.data.readonly()}
                control={
                  <ActionMenu
                    title={ruleTitle(rule())}
                    trigger={<IconButton icon="ellipsis" label={`${t("moreActions")} ${ruleTitle(rule())}`} disabled={host.data.readonly()} testID={`guard-rule-more:${rule().id}`} />}
                    items={[
                      { id: "edit", label: t("btGuardClientRuleEdit"), icon: "pencil", onSelect: () => edit(untracked(rule).id) },
                      { id: "delete", label: t("btGuardClientRuleDelete"), icon: "trash-2", destructive: true, onSelect: () => void remove(untracked(rule)) },
                    ]}
                  />
                }
                testID={`guard-rule:${rule().id}`}
              />
            )}
          </ReorderList>
        </Section>
      </If>
      <CloudRules rules={state.data()?.cloudRules ?? []} inactive={!host.settings.flag("bt_guard_cloud_enabled") || state.data()?.cloud.stale === true} />
    </HostSettingsPage>
  );
}

function CloudRules(props: { rules: readonly BtGuardClientRuleDto[]; inactive: boolean }): JSX.Element {
  const shown = signal(CLOUD_PAGE);
  return (
    <If when={props.rules.length > 0}>
      <Section title={t("btGuardCloudRules")} description={t("btGuardCloudRulesDesc")} footer={props.inactive ? t("btGuardCloudRulesInactive") : undefined}>
        <Each of={props.rules.slice(0, shown())} key={(rule) => rule.id}>
          {(rule) => <Row title={ruleTitle(rule())} description={ruleDetail(rule())} />}
        </Each>
        <If when={shown() < props.rules.length}>
          <Row
            title={t("btGuardLoadMore", { shown: shown(), total: props.rules.length })}
            tone="primary"
            accessory="none"
            onPress={() => shown.update((n) => n + CLOUD_PAGE)}
            testID="guard-cloud-rules-more"
          />
        </If>
      </Section>
    </If>
  );
}
