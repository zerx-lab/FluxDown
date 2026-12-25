// 下载时用什么身份请求：全局 User-Agent、按网站的 User-Agent、按网站补的请求头。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import type { JsonValue } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import {
  createSiteUserAgentRulesWriter,
  parseSiteUserAgentRules,
  SITE_REQUEST_HEADERS_KEY,
  SITE_USER_AGENT_RULES_KEY,
  type SiteUserAgentRule,
  UA_PRESETS,
} from "../../../shared/settings";
import { router, type SheetControl, usePageHost, usePageState } from "../../../shell";
import type { SettingsAccess } from "../../../store";
import { animateNextUpdate } from "../../../theme/motion";
import { Button, Field, IconButton, ReorderList, Row, Section, SelectSheet } from "../../../ui";
import { SettingItem } from "../app/focus";
import { HostSettingsPage } from "../services/rows";
import { saveError } from "../services/text";
import { EditorSheet } from "./EditorSheet";
import { hostHas } from "./hostKeys";
import { placed, useEditableList } from "./lists";
import { SiteHeaders } from "./SiteHeaders";
import { useSaver } from "./saver";
import { CheckedTextBox, useTextDraft } from "./texts";

const UA_KEY = "global_user_agent";

/** 控制字符不能放进请求头；制表符除外。 */
// biome-ignore lint/suspicious/noControlCharactersInRegex: 就是要找出控制字符
const CONTROL = /[\u0000-\u0008\u000a-\u001f\u007f]/;

interface Preset {
  name: string;
  value: string;
}

/** 内置的浏览器标识加上用户在主机上保存过的预设。 */
function presets(settings: SettingsAccess): Preset[] {
  const saved: JsonValue = settings.value("download.user_agent_presets");
  const own = (Array.isArray(saved) ? saved : []).flatMap((entry): Preset[] => {
    const { name, value } = (entry ?? {}) as Partial<Record<"name" | "value", unknown>>;
    return typeof name === "string" && typeof value === "string" && name.trim() !== "" && value.trim() !== ""
      ? [{ name: name.trim(), value: value.trim() }]
      : [];
  });
  const known = new Set<string>();
  return [...UA_PRESETS.map(({ label, value }) => ({ name: label, value })), ...own].filter(({ value }) => {
    if (known.has(value)) return false;
    known.add(value);
    return true;
  });
}

export function UserAgentPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("appHostSetIdentity")}>
      <GlobalAgent />
      <If when={hostHas(SITE_USER_AGENT_RULES_KEY)}>
        <SiteAgents />
      </If>
      <If when={hostHas(SITE_REQUEST_HEADERS_KEY)}>
        <SiteHeaders />
      </If>
    </HostSettingsPage>
  );
}

const CUSTOM = "custom";

function GlobalAgent(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const saver = useSaver();
  const choosing = signal(false);
  const expanded = usePageState(`custom:${UA_KEY}`, () => false);
  const draft = useTextDraft({
    name: UA_KEY,
    title: "User-Agent",
    check: (typed) => (CONTROL.test(typed) ? t("appHostSetAgentInvalid") : null),
  });
  const value = () => settings.text(UA_KEY);
  const preset = () => presets(settings).find((entry) => entry.value === value());
  const known = () => value() === "" || preset() !== undefined;
  const custom = () => expanded() || !known();
  return (
    <Section title={t("appHostSetAllDownloads")}>
      <SettingItem id={UA_KEY}>
        <Row
          title="User-Agent"
          description={t("userAgentDesc")}
          value={known() ? (preset()?.name ?? t("userAgentPresetDefault")) : t("userAgentPresetCustom")}
          accessory="menu"
          onPress={() => choosing.set(true)}
          error={custom() ? null : saveError(host, UA_KEY)}
          readOnly={host.data.readonly()}
          testID="global-agent"
        />
        <SelectSheet
          open={choosing()}
          onClose={() => choosing.set(false)}
          title="User-Agent"
          options={[
            { key: "", label: t("userAgentPresetDefault") },
            ...presets(settings).map(({ name, value: key }) => ({ key, label: name, detail: key })),
            { key: CUSTOM, label: t("userAgentPresetCustom") },
          ]}
          selected={custom() ? CUSTOM : value()}
          onSelect={(key) => {
            draft.discard();
            expanded.set(key === CUSTOM);
            if (key !== CUSTOM) void saver.set(UA_KEY, "User-Agent", key);
          }}
        />
      </SettingItem>
      <If when={custom()}>
        <CheckedTextBox
          name={UA_KEY}
          title={t("userAgentPresetValue")}
          kind="code"
          placeholder={t("userAgentPlaceholder")}
          draft={draft}
        />
      </If>
    </Section>
  );
}

// —— 按网站的 User-Agent ——

const storedAgents = (settings: SettingsAccess): readonly SiteUserAgentRule[] =>
  parseSiteUserAgentRules(settings.text(SITE_USER_AGENT_RULES_KEY)) ?? [];
const agentKey = (rule: SiteUserAgentRule): string => `${rule.domain}\n${rule.includeSubdomains}\n${rule.userAgent}`;

function SiteAgents(): JSX.Element {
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
    <SettingItem id={SITE_USER_AGENT_RULES_KEY}>
      <Section
        title={t("siteUserAgentRules")}
        description={t("appHostSetAgentRulesDesc")}
        action={
          <Button
            label={t("proxyRulesAdd")}
            variant="ghost"
            size="sm"
            disabled={host.data.readonly() || broken()}
            onPress={() => router.present({ name: "siteAgent" })}
            testID="site-agent-add"
          />
        }
      >
        <If when={list.error() ?? (broken() ? t("appHostSetListUnreadable") : null)}>
          {(message) => <Row title={t("appHostSetNotSaved")} error={message()} />}
        </If>
        <If when={list.items().length > 0} else={<Row title={t("proxyRulesEmptyTitle")} />}>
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
        </If>
      </Section>
    </SettingItem>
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
