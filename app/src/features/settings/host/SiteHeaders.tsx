// 按网站附加的请求头：列表，以及编辑一个网站的面板。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { RpcError } from "../../../shared/reducer";
import {
  type ConfigListDeps,
  createConfigListPatcher,
  parseSiteRequestHeaders,
  SITE_REQUEST_HEADERS_KEY,
  siteRequestHeadersDraft,
  siteRequestHeadersFields,
  type SiteRequestHeadersRule,
} from "../../../shared/settings";
import { router, type SheetControl, usePageHost } from "../../../shell";
import { settings as current, type SettingsAccess } from "../../../store";
import { animateNextUpdate } from "../../../theme/motion";
import { Banner, EmptyState, Field, Row, Section, TextArea } from "../../../ui";
import { hasLoginHeader } from "../../task/rules";
import { HostSettingsPage } from "../services/rows";
import { EditorSheet } from "./EditorSheet";

const headersWriter = (deps: ConfigListDeps) =>
  createConfigListPatcher<SiteRequestHeadersRule>(
    deps,
    SITE_REQUEST_HEADERS_KEY,
    (raw) => {
      const rules = parseSiteRequestHeaders(raw);
      // 读不懂的内容不能当成空列表写回去。
      if (rules === null) throw new Error("site_request_headers is unreadable");
      return rules;
    },
    (rules) => (rules.length === 0 ? "" : JSON.stringify(rules)),
  );

const headersOf = (settings: SettingsAccess): readonly SiteRequestHeadersRule[] | null =>
  parseSiteRequestHeaders(settings.text(SITE_REQUEST_HEADERS_KEY));

/** 「网站」页入口右侧的当前值。 */
export const siteHeadersValue = (): string => {
  const count = headersOf(current)?.length ?? 0;
  return count === 0 ? t("setValueUnset") : t("setValueSites", { n: count });
};

const add = () => router.present({ name: "siteHeaders" });

export function SiteHeadersPage(): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const stored = () => headersOf(settings);
  return (
    <HostSettingsPage
      title={t("setSubSiteHeaders")}
      actions={[{ id: "site-headers-add", icon: "plus", label: t("proxyRulesAdd"), disabled: host.data.readonly() || stored() === null, onPress: add }]}
    >
      <If when={stored() === null}>
        <Banner tone="error" title={t("appHostSetListUnreadable")} />
      </If>
      <If when={stored()?.length === 0}>
        <EmptyState
          icon="globe"
          title={t("proxyRulesEmptyTitle")}
          message={t("appHostSetHeadersDesc")}
          actions={[{ label: t("proxyRulesAdd"), onPress: add, disabled: host.data.readonly() }]}
        />
      </If>
      <If when={(stored() ?? []).length > 0}>
        <Section description={t("appHostSetHeadersDesc")}>
          <Each of={stored() ?? []} key={(rule) => rule.origin}>
            {(rule) => (
              <Row
                title={rule().origin}
                description={Object.keys(rule().headers).join(", ")}
                readOnly={host.data.readonly()}
                onPress={() => router.present({ name: "siteHeaders", origin: rule().origin })}
                testID={`site-headers-${rule().origin}`}
              />
            )}
          </Each>
        </Section>
      </If>
    </HostSettingsPage>
  );
}

export function SiteHeadersSheet(props: { params: { origin?: string }; sheet: SheetControl }): JSX.Element {
  const given = untracked(() => props.params.origin);
  const { settings } = usePageHost();
  const original = untracked(() => headersOf(settings))?.find((rule) => rule.origin === given) ?? null;
  const initial = siteRequestHeadersFields(original);
  // 只遮住已存的登录信息；按打开时的内容定，正在写的不会中途被遮住。
  const hasLogin = hasLoginHeader(initial.extra);
  const fields = signal(initial);
  const invalid = signal(false);
  const change = (patch: Partial<typeof initial>) => {
    invalid.set(false);
    fields.update((all) => ({ ...all, ...patch }));
  };

  /** 只改打开时看到的那一条；它已在别处变了就不写入。 */
  const write = async (rule: SiteRequestHeadersRule | null): Promise<true | string> => {
    let problem: string | null = null;
    await settings.writer(headersWriter)((rules) => {
      problem = null;
      const at = original === null ? -1 : rules.findIndex((each) => JSON.stringify(each) === JSON.stringify(original));
      if (original !== null && at < 0) problem = t("appHostSetRuleChanged");
      else if (rule !== null && rules.some((each, index) => index !== at && each.origin === rule.origin)) problem = t("appHostSetHeadersTaken");
      if (problem !== null) return null;
      if (rule === null) return rules.filter((_, index) => index !== at);
      return at < 0 ? [...rules, rule] : rules.map((each, index) => (index === at ? rule : each));
    });
    return problem ?? true;
  };
  const save = async (): Promise<boolean | string> => {
    const { origin, referer, extra } = untracked(fields);
    const rule = siteRequestHeadersDraft(origin, referer, extra);
    if (rule === null) {
      invalid.set(true);
      return false;
    }
    try {
      if (original === null) animateNextUpdate();
      return await write(rule);
    } catch (error) {
      if (!(error instanceof RpcError) || !error.is("invalidArgument")) throw error;
      invalid.set(true);
      return false;
    }
  };

  return (
    <EditorSheet
      sheet={props.sheet}
      title={t(original ? "siteUserAgentEdit" : "siteRequestHeadersAdd")}
      dirty={fields().origin !== initial.origin || fields().referer !== initial.referer || fields().extra !== initial.extra}
      onSave={save}
      remove={
        original
          ? {
              label: t("appHostSetRuleRemove"),
              title: t("proxyRuleDeleteConfirm", { name: original.origin }),
              run: () => {
                animateNextUpdate();
                return write(null);
              },
            }
          : undefined
      }
    >
      <If when={invalid()}>
        <Banner tone="error" title={t("appHostSetNotSaved")} message={t("siteRequestHeadersInvalid")} />
      </If>
      <Field
        label={t("appHostSetHeadersOrigin")}
        kind="url"
        placeholder="https://files.example.net"
        value={fields().origin}
        onChange={(origin) => change({ origin })}
        returnKey="next"
        testID="site-headers-origin"
      />
      <Field
        label={t("siteRequestHeadersReferer")}
        kind="url"
        placeholder="https://www.example.com/"
        value={fields().referer}
        onChange={(referer) => change({ referer })}
        returnKey="next"
        testID="site-headers-referer"
      />
      <TextArea
        label={t("siteRequestHeadersExtra")}
        kind="code"
        hint={t("siteRequestHeadersExtraHint")}
        conceal={hasLogin ? t("appTaskHeadersConcealed") : undefined}
        value={fields().extra}
        onChange={(extra) => change({ extra })}
        testID="site-headers-extra"
      />
    </EditorSheet>
  );
}
