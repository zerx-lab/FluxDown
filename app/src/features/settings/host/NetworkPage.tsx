// 当前主机怎样连到网络：代理、站点规则与凭据、CDN 加速。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import type { ProxyTestRequest, SystemProxyDto } from "../../../shared/protocol";
import { daemonConfigField } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import { enabledRuleCount, manualEndpoint, parseProxyRules, PROXY_RULES_KEY } from "../../../shared/settings";
import { reasonOf, router, usePageHost } from "../../../shell";
import { settings as current, type SettingsAccess } from "../../../store";
import { Disclosure, Row, Section, type SelectOption } from "../../../ui";
import { SettingItem, useFocusOn } from "../app/focus";
import { ChoiceSetting, HostSettingsPage, TextSetting, ToggleSetting } from "../services/rows";
import { hostHas } from "./hostKeys";
import { PresetNumber } from "./numbers";
import { CheckedText, ProtocolProxy, SecretText } from "./texts";

/** 各协议单独的代理键；另外两个协议由登记它们的页面提供。 */
export const PROTOCOLS = [
  ["proxy_protocol_http", "HTTP / HTTPS"],
  ["proxy_protocol_ftp", "FTP"],
  ["proxy_protocol_hls", "HLS"],
  ["proxy_protocol_dash", "DASH"],
] as const;

const modeOf = (settings: SettingsAccess): string => settings.text("proxy_mode");
const endpointOf = (settings: SettingsAccess): string =>
  manualEndpoint(settings.text("proxy_type"), settings.text("proxy_host"), settings.text("proxy_port"));

const proxyModes = (): SelectOption[] => [
  { key: "none", label: t("proxyModeNone"), detail: t("proxyModeNoneDesc") },
  { key: "auto", label: t("proxyModeAuto"), detail: t("appHostSetProxyAuto") },
  { key: "manual", label: t("proxyModeManual"), detail: t("proxyModeManualDesc") },
  { key: "system", label: t("proxyModeSystem"), detail: t("proxyModeSystemDesc") },
];

/** 设置首页那一行右侧的当前值。 */
export const proxyModeName = (): string => proxyModes().find(({ key }) => key === modeOf(current))?.label ?? "";

export function NetworkPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("appHostSetNetwork")}>
      <ModeSection />
      <ServerSection />
      <SitesSection />
      <If when={hostHas("proxy_protocol_http")}>
        <ProtocolSection />
      </If>
      <SpeedupSection />
    </HostSettingsPage>
  );
}

function ModeSection(): JSX.Element {
  const { settings, hostId } = usePageHost();
  const local = hostId === LOCAL_HOST_ID;
  const mode = () => modeOf(settings);
  // 手机系统不向应用提供代理设置，本机选「系统代理」等于直连，所以不列出；从别处带来的旧值仍显示。
  const options = () => proxyModes().filter(({ key }) => key !== "system" || !local || mode() === "system");
  const note = () => {
    const count = enabledRuleCount(settings.text(PROXY_RULES_KEY));
    if (mode() === "manual" && endpointOf(settings) === "") return t("appHostSetProxyIncomplete");
    if (mode() === "system" && local) return t("appHostSetProxyNoSystem");
    return count > 0 ? t("proxyRulesActiveHint", { count }) : undefined;
  };
  return (
    <Section title={t("proxySettings")} description={t("appHostSetProxyScope")} footer={note()}>
      <ChoiceSetting name="proxy_mode" title={t("appHostSetProxyMode")} options={options()} />
      <If when={mode() === "system" && !local}>
        <SystemProxy />
      </If>
    </Section>
  );
}

function SystemProxy(): JSX.Element {
  const host = usePageHost();
  const found = signal<SystemProxyDto | null>(null);
  const error = signal<string | null>(null);
  host.rpc.daemon.config.systemProxy().then(
    (result) => found.set(result),
    (reason) => error.set(reasonOf(reason, host.name())),
  );
  const status = () => {
    const proxy = found();
    if (proxy === null) return error() === null ? t("proxySystemDetecting") : undefined;
    return proxy.detected
      ? manualEndpoint(proxy.proxyType, proxy.host, String(proxy.port)) || t("proxySystemDetected")
      : t("proxySystemNotConfigured");
  };
  return (
    <>
      <Row title={t("appHostSetSystemProxy")} description={status()} error={error()} testID="system-proxy" />
      <If when={found()?.detected}>
        <ConnectionTest
          request={() => {
            const proxy = untracked(found);
            return {
              proxyType: proxy?.proxyType ?? "",
              host: proxy?.host ?? "",
              port: String(proxy?.port ?? 0),
              username: "",
              password: "",
            };
          }}
        />
      </If>
    </>
  );
}

/** 只写地址本身；带协议、路径或空格时引擎连不上。 */
const checkHost = (value: string): string | null => (/[\s/@]|:\/\//.test(value) ? t("appHostSetHostInvalid") : null);

const checkPort = (value: string): string | null => {
  if (value === "") return null;
  const port = /^\d+$/.test(value) ? Number(value) : 0;
  return port >= 1 && port <= 65_535 ? null : t("appHostSetNumberRange", { min: 1, max: 65_535 });
};

function ServerSection(): JSX.Element {
  const { settings } = usePageHost();
  const mode = () => modeOf(settings);
  const focused = useFocusOn("proxy_type", "proxy_host", "proxy_port", "proxy_username", "proxy_password", "proxy_no_list");
  // 站点规则也能指定走手动代理，此时即使模式是直连也要能填服务器。
  const needed = () =>
    focused ||
    mode() === "manual" ||
    mode() === "auto" ||
    parseProxyRules(settings.text(PROXY_RULES_KEY)).some((rule) => rule.action === "manual");
  return (
    <If when={needed()}>
      <Section title={t("appHostSetProxyServer")}>
        <ChoiceSetting
          name="proxy_type"
          title={t("proxyType")}
          options={(daemonConfigField("proxy_type")?.options ?? []).map((key) => ({ key, label: key.toUpperCase() }))}
        />
        <CheckedText name="proxy_host" title={t("proxyHost")} kind="url" placeholder={t("proxyHostPlaceholder")} check={checkHost} />
        <CheckedText name="proxy_port" title={t("proxyPort")} kind="number" placeholder={t("proxyPortPlaceholder")} check={checkPort} />
        <CheckedText name="proxy_username" title={t("proxyUsername")} kind="code" placeholder={t("proxyUsernamePlaceholder")} />
        <SecretText name="proxy_password" title={t("proxyPassword")} />
        <TextSetting
          name="proxy_no_list"
          title={t("proxyNoList")}
          description={t("proxyNoListDesc")}
          placeholder={t("proxyNoListPlaceholder")}
          kind="code"
        />
        <ConnectionTest
          disabled={endpointOf(settings) === ""}
          request={() =>
            untracked(() => ({
              proxyType: settings.text("proxy_type"),
              host: settings.text("proxy_host"),
              port: settings.text("proxy_port"),
              username: settings.text("proxy_username"),
              password: settings.text("proxy_password"),
            }))
          }
        />
      </Section>
    </If>
  );
}

function ConnectionTest(props: { request: () => ProxyTestRequest; disabled?: boolean }): JSX.Element {
  const host = usePageHost();
  const { settings, rpc } = host;
  const busy = signal(false);
  const result = signal<{ text: string; failed: boolean } | null>(null);
  // 改过地址或账号后，旧结果不再有意义。
  effect(() => {
    endpointOf(settings);
    settings.text("proxy_username");
    settings.text("proxy_password");
    untracked(() => result.set(null));
  });
  const run = async () => {
    busy.set(true);
    result.set(null);
    try {
      await settings.flush();
      const { latencyMs } = await rpc.daemon.config.proxyTest(props.request());
      result.set({ text: t("proxyTestSuccess", { ms: latencyMs }), failed: false });
    } catch (error) {
      const tls = error instanceof RpcError && /did not accept a TLS handshake/i.test(error.message);
      const reason = tls ? t("proxyTestTlsEndpointHint") : reasonOf(error, host.name());
      result.set({ text: t("proxyTestFailed", { error: reason }), failed: true });
    } finally {
      busy.set(false);
    }
  };
  const outcome = (failed: boolean) => {
    const last = result();
    return last?.failed === failed ? last.text : undefined;
  };
  return (
    <Row
      title={t("proxyTestConnection")}
      description={props.disabled ? t("appHostSetProxyIncomplete") : outcome(false)}
      error={outcome(true)}
      tone="primary"
      accessory="none"
      busy={busy()}
      readOnly={host.data.readonly() || props.disabled === true}
      onPress={() => void run()}
      testID="proxy-test"
    />
  );
}

function SitesSection(): JSX.Element {
  const { settings } = usePageHost();
  const count = () => parseProxyRules(settings.text(PROXY_RULES_KEY)).length;
  return (
    <Section title={t("appHostSetSitesTitle")}>
      <If when={hostHas(PROXY_RULES_KEY)}>
        <SettingItem id={PROXY_RULES_KEY}>
          <Row
            title={t("appHostSetProxyRules")}
            description={t("proxyRulesEmptyDesc")}
            value={count() > 0 ? String(count()) : undefined}
            onPress={() => router.push({ name: "proxyRules" })}
            testID="open-proxy-rules"
          />
        </SettingItem>
      </If>
      <SettingItem id="site_auth">
        <Row
          title={t("settingsSiteAuthTitle")}
          description={t("appHostSetSiteAuthDesc")}
          onPress={() => router.push({ name: "siteCredentials" })}
          testID="open-site-credentials"
        />
      </SettingItem>
    </Section>
  );
}

function ProtocolSection(): JSX.Element {
  const { settings } = usePageHost();
  const names = PROTOCOLS.map(([name]) => name);
  const open = signal(useFocusOn(...names));
  const changed = () => names.filter((name) => settings.text(name) !== "").length;
  return (
    <Disclosure
      title={t("appHostSetPerProtocol")}
      summary={changed() > 0 ? t("appHostSetPerProtocolCount", { n: changed() }) : t("appHostSetFollowGlobal")}
      open={open()}
      onOpenChange={(next) => open.set(next)}
      testID="per-protocol"
    >
      <Section footer={t("proxyRuleProxyUrlHint")}>
        <Each of={PROTOCOLS}>{(entry) => <ProtocolProxy name={entry()[0]} title={entry()[1]} />}</Each>
      </Section>
    </Disclosure>
  );
}

function SpeedupSection(): JSX.Element {
  const { settings, hostId } = usePageHost();
  const proxied = () =>
    (modeOf(settings) === "manual" && endpointOf(settings) !== "") ||
    (modeOf(settings) === "system" && hostId !== LOCAL_HOST_ID);
  return (
    <Section title={t("appHostSetSpeedup")}>
      <If when={hostHas("cdn_crowd_enabled")}>
        <ToggleSetting name="cdn_crowd_enabled" title={t("cdnCrowdEnabled")} description={t("cdnCrowdEnabledDesc")} />
      </If>
      <ToggleSetting
        name="cdn_multi_enabled"
        title={t("cdnMultiEnabled")}
        description={proxied() ? t("appHostSetCdnProxied") : t("cdnMultiEnabledDesc")}
      />
      <If when={settings.flag("cdn_multi_enabled")}>
        <PresetNumber
          name="cdn_max_nodes"
          title={t("cdnMaxNodes")}
          description={t("cdnMaxNodesDesc")}
          presets={[{ value: 0, label: t("auto") }, ...[2, 4, 8].map((value) => ({ value, label: String(value) }))]}
          customTitle={t("appHostSetCdnNodes")}
        />
      </If>
      <If when={hostHas("multi_nic_enabled")}>
        <ToggleSetting name="multi_nic_enabled" title={t("multiNicEnabled")} description={t("multiNicEnabledDesc")} />
      </If>
    </Section>
  );
}
