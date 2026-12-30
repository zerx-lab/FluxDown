// 按网站的 User-Agent：列表可排序，取第一条匹配的；点按编辑。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { RpcError } from "../../../shared/reducer";
import {
  createSiteUserAgentRulesWriter,
  parseSiteUserAgentRules,
  SITE_USER_AGENT_RULES_KEY,
  type SiteUserAgentRule,
} from "../../../shared/settings";
import { router, type SheetControl, usePageHost } from "../../../shell";
import { settings as current, type SettingsAccess } from "../../../store";
import { animateNextUpdate } from "../../../theme/motion";
import { Banner, EmptyState, Field, IconButton, ReorderList, Row, Section, SelectSheet } from "../../../ui";
import { HostSettingsPage } from "../services/rows";
import { EditorSheet } from "./EditorSheet";
import { placed, useEditableList } from "./lists";
import { CONTROL, presets } from "./userAgents";

const storedAgents = (settings: SettingsAccess): readonly SiteUserAgentRule[] =>
  parseSiteUserAgentRules(settings.text(SITE_USER_AGENT_RULES_KEY)) ?? [];
const agentKey = (rule: SiteUserAgentRule): string => `${rule.domain}\n${rule.includeSubdomains}\n${rule.userAgent}`;

/** 「网站」页入口右侧的当前值。 */
export const siteAgentsValue = (): string => {
  const count = storedAgents(current).length;
  return count === 0 ? t("setValueUnset") : t("setValueRules", { n: count });
};

const add = () => router.present({ name: "siteAgent" });

export function SiteAgentsPage(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const list = useEditableList(() => t("siteUserAgentRules"), () => storedAgents(settings));
  const broken = () => parseSiteUserAgentRules(settings.text(SITE_USER_AGENT_RULES_KEY)) === null;
  const reorder = (order: readonly SiteUserAgentRule[], to: number) => {
    const baseline = untracked(() => storedAgents(settings));
    void list.apply(order, () =>
      settings.writer(createSiteUserAgentRulesWriter)(baseline, (rules) => placed(rules, agentKey, order, to) ?? rules),
    );
  };
  return (
    <HostSettingsPage
      title={t("setSubSiteUaTitle")}
      actions={[{ id: "site-agent-add", icon: "plus", label: t("proxyRulesAdd"), disabled: host.data.readonly() || broken(), onPress: add }]}
    >
      <If when={broken()}>
        <Banner tone="error" title={t("appHostSetListUnreadable")} />
      </If>
      <If when={list.error()}>
        {(message) => <Banner tone="error" title={t("appHostSetNotSaved")} message={message()} />}
      </If>
      <If when={!broken() && list.items().length === 0}>
        <EmptyState
          icon="globe"
          title={t("proxyRulesEmptyTitle")}
          message={t("appHostSetAgentRulesDesc")}
          actions={[{ label: t("proxyRulesAdd"), onPress: add, disabled: host.data.readonly() }]}
        />
      </If>
      <If when={list.items().length > 0}>
        <Section description={t("appHostSetAgentRulesDesc")}>
          <ReorderList
            items={list.items()}
            keyOf={agentKey}
            labelOf={(rule) => rule.domain}
            disabled={host.data.readonly()}
            onReorder={(order, { to }) => reorder(order, to)}
          >
            {(rule, index) => (
              <Row
                title={rule().includeSubdomains ? `${rule().domain}, *.${rule().domain}` : rule().domain}
                description={presets(settings).find(({ value }) => value === rule().userAgent)?.name ?? rule().userAgent}
                accessory="none"
                onPress={() => router.present({ name: "siteAgent", index: index() })}
                testID={`site-agent-${index()}`}
              />
            )}
          </ReorderList>
        </Section>
      </If>
    </HostSettingsPage>
  );
}

/** 面板里的必填说明只在按过「保存」之后出现。 */
const required = (checked: boolean, value: string): string | null =>
  checked && value.trim() === "" ? t("appHostSetRequired") : null;

export function SiteAgentSheet(props: { params: { index?: number }; sheet: SheetControl }): JSX.Element {
  const { settings } = usePageHost();
  const index = untracked(() => props.params.index);
  const baseline = untracked(() => storedAgents(settings));
  const original = index === undefined ? undefined : baseline[index];
  const initial = original ?? { domain: "", includeSubdomains: true, userAgent: "" };
  const draft = signal<SiteUserAgentRule>(initial);
  const checked = signal(false);
  const choosing = signal(false);
  const change = (patch: Partial<SiteUserAgentRule>) => draft.update((rule) => ({ ...rule, ...patch }));

  const write = async (edit: (rules: SiteUserAgentRule[]) => SiteUserAgentRule[]): Promise<true | string> => {
    const saved = await settings.writer(createSiteUserAgentRulesWriter)(original === undefined ? null : baseline, edit);
    return saved || t("appHostSetRuleChanged");
  };
  const save = async (): Promise<boolean | string> => {
    checked.set(true);
    const typed = untracked(draft);
    const rule = { ...typed, domain: typed.domain.trim(), userAgent: typed.userAgent.trim() };
    if (rule.domain === "" || rule.userAgent === "") return false;
    try {
      if (original === undefined) animateNextUpdate();
      return await write((rules) => (original === undefined ? [...rules, rule] : rules.map((each, at) => (at === index ? rule : each))));
    } catch (error) {
      if (error instanceof RpcError && error.is("invalidArgument")) return t("siteUserAgentInvalid");
      throw error;
    }
  };

  return (
    <EditorSheet
      sheet={props.sheet}
      title={t(original ? "siteUserAgentEdit" : "siteUserAgentAdd")}
      dirty={agentKey(draft()) !== agentKey(initial)}
      onSave={save}
      remove={
        original && {
          label: t("appHostSetRuleRemove"),
          title: t("proxyRuleDeleteConfirm", { name: original.domain }),
          run: () => {
            animateNextUpdate();
            return write((rules) => rules.filter((_, at) => at !== index));
          },
        }
      }
    >
      <Field
        label={t("siteUserAgentDomain")}
        kind="url"
        placeholder="example.com"
        value={draft().domain}
        error={required(checked(), draft().domain)}
        onChange={(domain) => change({ domain })}
        returnKey="next"
        testID="site-agent-domain"
      />
      <Section>
        <Row
          title={t("siteUserAgentSubdomains")}
          toggle={{ checked: draft().includeSubdomains, onChange: (includeSubdomains) => change({ includeSubdomains }) }}
          testID="site-agent-subdomains"
        />
      </Section>
      <Field
        label="User-Agent"
        kind="code"
        value={draft().userAgent}
        error={CONTROL.test(draft().userAgent) ? t("appHostSetAgentInvalid") : required(checked(), draft().userAgent)}
        onChange={(userAgent) => change({ userAgent })}
        trailing={<IconButton icon="list" label={t("appHostSetAgentPick")} onPress={() => choosing.set(true)} testID="site-agent-pick" />}
        testID="site-agent-value"
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("appHostSetAgentPick")}
        options={presets(settings).map(({ name, value }) => ({ key: value, label: name, detail: value }))}
        selected={draft().userAgent}
        onSelect={(userAgent) => change({ userAgent })}
      />
    </EditorSheet>
  );
}
