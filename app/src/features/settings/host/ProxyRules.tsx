// 站点代理规则：从上到下第一条命中的生效。列表里开关与排序，点按编辑；底部可以查一个网址会走哪个出口。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t, translate } from "../../../i18n";
import { randomUuid } from "../../../shared/files";
import type { ProxyRuleIssue } from "../../../shared/protocol";
import {
  displayEndpoint,
  encodeProxyRules,
  issueText,
  manualEndpoint,
  newProxyRule,
  parseProxyRules,
  PROXY_RULES_KEY,
  type ProxyRule,
  type RouteLines,
  routeLines,
  RULE_ACTIONS,
  type RuleAction,
  upserted,
} from "../../../shared/settings";
import { reasonOf, router, type SheetControl, usePageHost } from "../../../shell";
import type { SettingsAccess } from "../../../store";
import { animateNextUpdate } from "../../../theme/motion";
import { Banner, Button, EmptyState, Field, ReorderList, Row, Section, Segmented, SelectSheet, Switch, Text } from "../../../ui";
import { HostSettings } from "../HostSettings";
import { HostSettingsPage } from "../services/rows";
import { EditorSheet } from "./EditorSheet";
import { editProxyRules, placed, useEditableList } from "./lists";
import { RuleTrial } from "./RuleTrial";
import { hiddenLogin } from "./texts";

const stored = (settings: SettingsAccess): ProxyRule[] => parseProxyRules(settings.text(PROXY_RULES_KEY));

const actionName = (action: RuleAction): string => {
  switch (action) {
    case "direct":
      return t("proxyRuleActionDirect");
    case "system":
      return t("proxyRuleActionSystem");
    case "manual":
      return t("proxyRuleActionManual");
    case "custom":
      return t("proxyRuleActionCustom");
  }
};

const exitOf = (rule: ProxyRule): string =>
  rule.action === "custom" ? displayEndpoint(rule.proxy) : actionName(rule.action);

const add = () => router.present({ name: "proxyRule" });

export function ProxyRulesPage(): JSX.Element {
  return <HostSettings title={t("appHostSetProxyRules")}>{() => <RulesPage />}</HostSettings>;
}

function RulesPage(): JSX.Element {
  const host = usePageHost();
  const list = useEditableList(() => t("appHostSetProxyRules"), () => stored(host.settings));
  const toggle = (id: string, enabled: boolean) => {
    const change = (rules: readonly ProxyRule[]) => rules.map((rule) => (rule.id === id ? { ...rule, enabled } : rule));
    void list.apply(change(untracked(list.items)), () =>
      editProxyRules(host, (rules) => (rules.some((rule) => rule.id === id) ? change(rules) : null)),
    );
  };
  return (
    <HostSettingsPage
      title={t("appHostSetProxyRules")}
      actions={[{ id: "proxy-rule-add", icon: "plus", label: t("proxyRulesAdd"), disabled: host.data.readonly(), onPress: add }]}
    >
      <If when={list.error()}>
        {(message) => <Banner tone="error" title={t("appHostSetNotSaved")} message={message()} />}
      </If>
      <If
        when={list.items().length > 0}
        else={
          <EmptyState
            icon="waypoints"
            title={t("proxyRulesEmptyTitle")}
            message={t("proxyRulesEmptyDesc")}
            actions={[{ label: t("proxyRulesAdd"), onPress: add, disabled: host.data.readonly() }]}
          />
        }
      >
        <Section description={t("appHostSetRulesDesc")} footer={t("appHostSetRulesScope")}>
          <ReorderList
            items={list.items()}
            keyOf={(rule) => rule.id}
            labelOf={(rule) => rule.name || rule.pattern}
            disabled={host.data.readonly()}
            onReorder={(order, { to }) =>
              void list.apply(order, () => editProxyRules(host, (rules) => placed(rules, (rule) => rule.id, order, to)))
            }
          >
            {(rule) => (
              <Row
                title={rule().name || rule().pattern}
                titleLines={2}
                description={rule().name === "" ? exitOf(rule()) : `${rule().pattern}\n${exitOf(rule())}`}
                accessory="none"
                onPress={() => router.present({ name: "proxyRule", id: rule().id })}
                control={
                  <Switch
                    checked={rule().enabled}
                    onChange={(enabled) => toggle(rule().id, enabled)}
                    disabled={host.data.readonly()}
                    accessibilityLabel={`${t("proxyRuleEnabled")} ${rule().name || rule().pattern}`}
                    testID={`proxy-rule-switch-${rule().id}`}
                  />
                }
                testID={`proxy-rule-${rule().id}`}
              />
            )}
          </ReorderList>
        </Section>
      </If>
      <RouteTest />
    </HostSettingsPage>
  );
}

/** 用主机上已保存的规则与模式查一个网址；匹配由引擎判断，这里不自己算。 */
function RouteTest(): JSX.Element {
  const host = usePageHost();
  const { rpc } = host;
  const url = signal("");
  const busy = signal(false);
  const error = signal<string | null>(null);
  const lines = signal<RouteLines | null>(null);
  const run = async () => {
    const target = untracked(url).trim();
    if (target === "" || untracked(busy)) return;
    busy.set(true);
    error.set(null);
    lines.set(null);
    try {
      const response = await rpc.daemon.config.proxyRoute({ url: target });
      if (untracked(url).trim() === target) lines.set(routeLines(translate, response));
    } catch (reason) {
      error.set(reasonOf(reason, host.name()));
    } finally {
      busy.set(false);
    }
  };
  return (
    <Section title={t("proxyRouteTest")} description={t("proxyRouteTestDesc")}>
      <View class="gap-3 px-4 py-3">
        <Field
          label={t("appHostSetUrl")}
          kind="url"
          placeholder={t("proxyRouteUrlPlaceholder")}
          value={url()}
          error={error()}
          onChange={(value) => {
            url.set(value);
            lines.set(null);
          }}
          returnKey="go"
          onSubmit={() => void run()}
          testID="route-url"
        />
        <If when={lines()}>
          {(result) => (
            <View class="gap-1" accessible accessibilityLiveRegion="polite" testID="route-result">
              <If when={result().title}>{(title) => <Text weight="medium">{title().text}</Text>}</If>
              <Text tone={result().detail.tone === "warning" ? "warning" : "muted"}>{result().detail.text}</Text>
            </View>
          )}
        </If>
        <Button
          variant="secondary"
          label={t("proxyRouteCheck")}
          busy={busy()}
          disabled={host.data.readonly() || url().trim() === ""}
          onPress={() => void run()}
          testID="route-check"
        />
      </View>
    </Section>
  );
}

const same = (a: ProxyRule, b: ProxyRule): boolean => encodeProxyRules([a]) === encodeProxyRules([b]);

export function ProxyRuleSheet(props: { params: { id?: string }; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const id = untracked(() => props.params.id);
  const original = untracked(() => stored(settings)).find((rule) => rule.id === id);
  const initial = original ?? newProxyRule(randomUuid());
  const draft = signal<ProxyRule>(initial);
  const issues = signal<readonly ProxyRuleIssue[]>([]);
  const proxyTyped = signal(false);
  const choosing = signal(false);

  const change = (patch: Partial<ProxyRule>) => {
    issues.set([]);
    draft.update((rule) => ({ ...rule, ...patch }));
  };
  const issue = (...fields: string[]) => {
    const found = issues().find((each) => fields.includes(each.field));
    return found ? issueText(translate, found) : null;
  };
  const cleaned = (): ProxyRule => {
    const rule = untracked(draft);
    return {
      ...rule,
      name: rule.name.trim(),
      pattern: rule.pattern.trim(),
      proxy: rule.action === "custom" ? rule.proxy.trim() : "",
    };
  };

  const save = async (): Promise<boolean | string> => {
    const rule = cleaned();
    const next = upserted(untracked(() => stored(settings)), rule);
    const index = next.findIndex((each) => each.id === rule.id);
    const response = await host.rpc.daemon.config.proxyRoute({ url: "", rules: encodeProxyRules(next) });
    const own = response.issues.filter((each) => each.index === index);
    issues.set(own);
    if (own.length > 0) {
      const other = own.find((each) => !["name", "pattern", "proxy"].includes(each.field));
      return other ? issueText(translate, other) : false;
    }
    if (original === undefined) animateNextUpdate();
    const saved = await editProxyRules(host, (rules) => {
      const current = rules.find((each) => each.id === rule.id);
      if (original === undefined) return current === undefined ? [...rules, rule] : null;
      return current !== undefined && same(current, original) ? upserted(rules, rule) : null;
    });
    return saved || t("appHostSetRuleChanged");
  };
  const remove = async (): Promise<boolean> => {
    animateNextUpdate();
    await editProxyRules(host, (rules) => rules.filter((rule) => rule.id !== initial.id));
    return true;
  };
  const actionHint = () => {
    switch (draft().action) {
      case "direct":
        return t("proxyRuleActionDirectHint");
      case "system":
        return t("proxyRuleActionSystemHint");
      case "manual": {
        const endpoint = manualEndpoint(settings.text("proxy_type"), settings.text("proxy_host"), settings.text("proxy_port"));
        return endpoint === "" ? t("proxyRuleActionManualMissing") : t("proxyRuleActionManualHint", { endpoint });
      }
      case "custom":
        return undefined;
    }
  };

  return (
    <EditorSheet
      sheet={props.sheet}
      title={t(original ? "proxyRuleEdit" : "proxyRuleNew")}
      dirty={!same(draft(), initial)}
      onSave={save}
      remove={
        original && {
          label: t("appHostSetRuleRemove"),
          title: t("proxyRuleDeleteConfirm", { name: original.name || original.pattern }),
          message: t("proxyRuleDeleteDesc"),
          run: remove,
        }
      }
    >
      <Segmented
        accessibilityLabel={t("proxyRuleMatch")}
        options={[
          { key: "domain", label: t("proxyRuleMatchDomain") },
          { key: "regex", label: t("proxyRuleMatchRegex") },
        ]}
        selected={draft().match}
        onSelect={(match) => change({ match })}
      />
      <Field
        label={t(draft().match === "regex" ? "proxyRuleMatchRegex" : "proxyRuleMatchDomain")}
        kind="code"
        placeholder={t(draft().match === "regex" ? "proxyRulePatternRegexPlaceholder" : "proxyRulePatternDomainPlaceholder")}
        hint={t(draft().match === "regex" ? "proxyRulePatternRegexHint" : "proxyRulePatternDomainHint")}
        error={issue("pattern")}
        value={draft().pattern}
        onChange={(pattern) => change({ pattern })}
        testID="rule-pattern"
      />
      <Section>
        <Row
          title={t("proxyRuleAction")}
          description={actionHint()}
          value={actionName(draft().action)}
          accessory="menu"
          onPress={() => choosing.set(true)}
          testID="rule-action"
        />
      </Section>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("proxyRuleAction")}
        options={RULE_ACTIONS.map((key) => ({ key, label: actionName(key) }))}
        selected={draft().action}
        onSelect={(action) => change({ action })}
      />
      <If when={draft().action === "custom"}>
        <Field
          label={t("proxyRuleProxyUrl")}
          kind="url"
          placeholder={t("proxyRuleProxyUrlPlaceholder")}
          hint={(proxyTyped() ? undefined : hiddenLogin(draft().proxy)) ?? t("proxyRuleProxyUrlHint")}
          error={issue("proxy")}
          value={proxyTyped() ? draft().proxy : displayEndpoint(draft().proxy)}
          onChange={(proxy) => {
            proxyTyped.set(true);
            change({ proxy });
          }}
          testID="rule-proxy"
        />
      </If>
      <Field
        label={t("proxyRuleName")}
        placeholder={t("proxyRuleNamePlaceholder")}
        error={issue("name")}
        value={draft().name}
        onChange={(name) => change({ name })}
        testID="rule-name"
      />
      <RuleTrial rule={draft()} onIssues={(found) => issues.set(found)} read={cleaned} />
    </EditorSheet>
  );
}
