// 新增或编辑一条客户端规则；写到一半的规则不能生效，按「保存」才写入。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import {
  CLIENT_RULE_ACTIONS, CLIENT_RULE_FIELDS, CLIENT_RULE_OPS, CLIENT_RULE_WHENS, type ClientRule, CLIENT_RULES_KEY, createClientRulesWriter, hasSameMatcher,
  MAX_BAN_MINUTES, MAX_REASON_CHARS, MAX_VALUE_CHARS, newClientRule, nextClientRuleId, parseClientRules, validateClientRule,
} from "../../../shared/settings";
import { reasonOf, type SheetControl, type Sheets, usePageHost, useUnsaved } from "../../../shell";
import { Banner, Button, Card, Field, NumberField, Row, SelectSheet, Sheet } from "../../../ui";
import { useSaver } from "../../settings/host/saver";
import { enumText } from "../task/guard";
import { suffix } from "./units";

type Choice = "field" | "op" | "action" | "when";

const CHOICES: Record<Choice, { keys: readonly string[]; prefix: string; title: () => string }> = {
  field: { keys: CLIENT_RULE_FIELDS, prefix: "btGuardClientRuleField", title: () => t("appGuardRuleField") },
  op: { keys: CLIENT_RULE_OPS, prefix: "btGuardClientRuleOp", title: () => t("appGuardRuleOp") },
  action: { keys: CLIENT_RULE_ACTIONS, prefix: "btGuardClientRuleAction", title: () => t("btGuardClientRuleAction") },
  when: { keys: CLIENT_RULE_WHENS, prefix: "btGuardClientRuleWhen", title: () => t("btGuardClientRuleWhen") },
};

const labelOf = (choice: Choice, key: string): string => enumText(CHOICES[choice].prefix, key === "peerIdPrefix" ? "peerId" : key);

export function ClientRuleSheet(props: { params: Sheets["guardClientRule"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const saved = untracked(() => parseClientRules(host.settings.text(CLIENT_RULES_KEY)));
  const existing = untracked(() => saved.find((rule) => rule.id === props.params.ruleId));
  const initial = existing ?? newClientRule(nextClientRuleId(saved));
  const draft = signal<ClientRule>(initial);
  const choosing = signal<Choice | null>(null);
  const touched = signal(false);
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const saver = useSaver(() => props.sheet.open);
  const title = () => t(existing === undefined ? "btGuardClientRuleAdd" : "btGuardClientRuleEdit");
  useUnsaved(() => !busy() && JSON.stringify(draft()) !== JSON.stringify(initial), title);
  const patch = (next: Partial<ClientRule>) => draft.update((rule) => ({ ...rule, ...next }));
  const issue = () => validateClientRule({ ...draft(), value: draft().value.trim() });
  const duplicate = () => {
    const { id, field, op, value } = draft();
    const others = parseClientRules(host.settings.text(CLIENT_RULES_KEY)).filter((rule) => rule.id !== id);
    return hasSameMatcher(others, field, op, value.trim());
  };
  const valueError = () => {
    if (issue() === "valueRequired") return touched() ? t("btGuardClientRuleValueRequired") : null;
    return duplicate() ? t("appGuardRuleDuplicate") : null;
  };

  const save = async () => {
    touched.set(true);
    if (untracked(issue) !== null || untracked(duplicate) || untracked(busy)) return;
    busy.set(true);
    failure.set(null);
    const rule = untracked(draft);
    try {
      await host.settings.writer(createClientRulesWriter).upsertClientRule({ ...rule, value: rule.value.trim(), reason: rule.reason.trim() }, existing === undefined);
      Haptics.notification("success");
      props.sheet.onClose();
    } catch (error) {
      const reason = reasonOf(error, host.name());
      failure.set(reason);
      saver.tellIfGone(title(), reason);
      Haptics.notification("error");
    } finally {
      busy.set(false);
    }
  };
  const choiceRow = (choice: Choice) => (
    <Row title={CHOICES[choice].title()} value={labelOf(choice, draft()[choice])} accessory="menu" onPress={() => choosing.set(choice)} testID={`guard-rule-${choice}`} />
  );

  return (
    <Sheet
      {...props.sheet}
      title={title()}
      description={t("appGuardScope", { host: host.name() })}
      footer={
        <Button block label={t("webhookSaveEndpoint")} busy={busy()} disabled={host.data.readonly()} onPress={() => void save()} testID="guard-rule-save" />
      }
      testID="guard-rule-sheet"
    >
      <View class="gap-4">
        <If when={failure()}>{(text) => <Banner tone="error" title={t("appBtSaveFailed")} message={text()} />}</If>
        <Card>
          {choiceRow("field")}
          {choiceRow("op")}
        </Card>
        <Field
          label={t("btGuardClientRuleValue")}
          value={draft().value}
          onChange={(value) => patch({ value })}
          kind="code"
          maxLength={MAX_VALUE_CHARS}
          placeholder={t("btGuardClientRuleValuePlaceholder")}
          error={valueError()}
          onBlur={() => touched.set(true)}
          testID="guard-rule-value"
        />
        <Card>
          {choiceRow("action")}
          {choiceRow("when")}
        </Card>
        <If when={draft().action === "ban"}>
          <NumberField
            label={t("appGuardRuleBanLength")}
            value={draft().banMinutes}
            onChange={(value) => patch({ banMinutes: value ?? 0 })}
            min={1}
            max={MAX_BAN_MINUTES}
            units={suffix(t("timeUnitMinutes"))}
            error={issue() === "banMinutes" ? t("appGuardRuleMinutes", { max: MAX_BAN_MINUTES }) : null}
            testID="guard-rule-minutes"
          />
        </If>
        <Field label={t("btGuardClientRuleReason")} value={draft().reason} onChange={(reason) => patch({ reason })} maxLength={MAX_REASON_CHARS} testID="guard-rule-reason" />
      </View>
      <Each of={Object.keys(CHOICES) as Choice[]} key={(choice) => choice}>
        {(choice) => (
          <SelectSheet
            open={choosing() === choice()}
            onClose={() => choosing.set(null)}
            title={CHOICES[choice()].title()}
            options={CHOICES[choice()].keys.map((key) => ({ key, label: labelOf(choice(), key) }))}
            selected={draft()[choice()]}
            onSelect={(key) => patch({ [choice()]: key } as Partial<ClientRule>)}
          />
        )}
      </Each>
    </Sheet>
  );
}
