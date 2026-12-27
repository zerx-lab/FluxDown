// 网站：下载时用什么身份访问；按网站的 User-Agent、登录信息与请求头在子页。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { reasonOf, usePageHost, usePageState } from "../../../shell";
import { Button, Row, Section, SelectSheet } from "../../../ui";
import { SettingItem } from "../app/focus";
import { SubpageRow } from "../PageRow";
import { HostSettingsPage } from "../services/rows";
import { saveError } from "../services/text";
import { useSaver } from "./saver";
import { CheckedTextBox, useTextDraft } from "./texts";
import { CONTROL, presets } from "./userAgents";

const UA_KEY = "global_user_agent";

export function SitesPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setPageSites")}>
      <GlobalAgent />
      <Section title={t("setSecAccess")}>
        <SubpageRow page="siteAuth" description={t("setSubSiteAuthNote")} />
        <SubpageRow page="siteHeaders" description={t("setSubSiteHeadersDesc")} />
        <LearnedLimits />
      </Section>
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
    <Section title={t("setSecIdentity")}>
      <SettingItem id={UA_KEY}>
        <Row
          title={t("setUserAgent")}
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
      <SubpageRow page="siteUa" />
    </Section>
  );
}

/** 服务器拒绝多连接后引擎记住的上限；对方放开限制后可以清除重学。 */
function LearnedLimits(): JSX.Element {
  const host = usePageHost();
  const { rpc } = host;
  const saver = useSaver();
  const count = signal<number | null>(null);
  const busy = signal(false);
  const error = signal<string | null>(null);
  const load = async (request: () => Promise<{ domainCount: number }>) => {
    busy.set(true);
    error.set(null);
    try {
      count.set((await request()).domainCount);
    } catch (reason) {
      error.set(reasonOf(reason, host.name()));
      saver.tellIfGone(untracked(() => t("setConnPolicyCache")), reasonOf(reason, host.name()));
    } finally {
      busy.set(false);
    }
  };
  // 打开时还没连上的，连上后再读。
  effect(() => {
    if (!host.data.readonly() && untracked(count) === null) untracked(() => void load(() => rpc.daemon.config.connPolicy()));
  });
  return (
    <SettingItem id="domain_conn_caps">
      <Row
        title={t("setConnPolicyCache")}
        description={
          count() === 0
            ? t("connPolicyCacheEmpty")
            : count() === null
              ? t("connPolicyCacheDesc")
              : `${t("appHostSetSites", { n: count() ?? 0 })}\n${t("connPolicyCacheDesc")}`
        }
        error={error()}
        trailing={
          <If when={(count() ?? 0) > 0}>
            <Button
              label={t("connPolicyCacheClear")}
              variant="secondary"
              size="sm"
              busy={busy()}
              disabled={host.data.readonly()}
              onPress={() => void load(() => rpc.daemon.config.clearConnPolicy())}
              testID="clear-conn-policy"
            />
          </If>
        }
      />
    </SettingItem>
  );
}
