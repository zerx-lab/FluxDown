// 代理：模式在主页面，服务器、站点规则、按协议设置各有子页。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import type { ProxyTestRequest, SystemProxyDto } from "../../../shared/protocol";
import { daemonConfigField } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import { enabledRuleCount, manualEndpoint, parseProxyRules, PROXY_RULES_KEY } from "../../../shared/settings";
import { type PageHost, reasonOf, settingsParts, usePageHost } from "../../../shell";
import { settings as current, type SettingsAccess } from "../../../store";
import { Button, Row, Section, type SelectOption } from "../../../ui";
import { SubpageRow } from "../PageRow";
import { ChoiceSetting, HostSettingsPage, TextSetting } from "../services/rows";
import { hostHas } from "./hostKeys";
import { CheckedTextBox, ProtocolProxy, SecretText, useSecretDraft, useTextDraft } from "./texts";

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

/** 首页与子页入口右侧的当前值。 */
export const proxyModeName = (): string => proxyModes().find(({ key }) => key === modeOf(current))?.label ?? "";
export const proxyServerName = (): string => endpointOf(current) || t("setValueUnset");
export const proxyRulesValue = (): string => {
  const count = parseProxyRules(current.text(PROXY_RULES_KEY)).length;
  return count === 0 ? t("setValueUnset") : t("setValueRules", { n: count });
};
export const protocolsValue = (): string | undefined => {
  const count = PROTOCOLS.filter(([name]) => current.text(name) !== "").length;
  return count === 0 ? undefined : t("appHostSetPerProtocolCount", { n: count });
};

/** 下载确定会走代理；此时多节点下载不起作用。 */
export const usesProxy = ({ settings, hostId }: PageHost): boolean =>
  (modeOf(settings) === "manual" && endpointOf(settings) !== "") || (modeOf(settings) === "system" && hostId !== LOCAL_HOST_ID);

export function ProxyPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setPageNetwork")}>
      <ModeSection />
      <Section>
        <SubpageRow page="proxyServer" />
        <SubpageRow page="proxyRules" description={t("setSubProxyRulesDesc")} />
        <SubpageRow page="proxyProtocols" />
      </Section>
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
    <Section footer={note()}>
      <ChoiceSetting
        name="proxy_mode"
        title={t("setProxySettings")}
        description={t("appHostSetProxyScope")}
        options={options()}
      />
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
  const load = () => {
    error.set(null);
    host.rpc.daemon.config.systemProxy().then(
      (result) => found.set(result),
      (reason) => error.set(reasonOf(reason, host.name())),
    );
  };
  // 连上（含重新连上）就读一次。
  effect(() => {
    if (!host.data.readonly()) untracked(load);
  });
  const status = () => {
    const proxy = found();
    if (proxy === null) return error() === null ? t("proxySystemDetecting") : undefined;
    return proxy.detected
      ? manualEndpoint(proxy.proxyType, proxy.host, String(proxy.port)) || t("proxySystemDetected")
      : t("proxySystemNotConfigured");
  };
  return (
    <>
      <Row
        title={t("appHostSetSystemProxy")}
        description={status()}
        error={error()}
        trailing={
          <If when={error()}>
            <Button size="sm" variant="ghost" label={t("mobileRetry")} disabled={host.data.readonly()} onPress={load} testID="system-proxy-retry" />
          </If>
        }
        testID="system-proxy"
      />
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

export function ProxyServerPage(): JSX.Element {
  const { settings } = usePageHost();
  const address = useTextDraft({ name: "proxy_host", title: t("proxyHost"), check: checkHost });
  const port = useTextDraft({ name: "proxy_port", title: t("proxyPort"), check: checkPort });
  const username = useTextDraft({ name: "proxy_username", title: t("proxyUsername") });
  const password = useSecretDraft("proxy_password", t("proxyPassword"));
  /** 键盘还开着就点测试时，框里的内容还没写入；有不合法的就不测。 */
  const commitDrafts = () => {
    for (const draft of [address, port, username, password]) draft.commit();
    return untracked(() => address.issue() === null && port.issue() === null);
  };
  return (
    <HostSettingsPage title={t("setSubProxyServer")}>
      <Section description={t("setSubProxyServerNote")}>
        <ChoiceSetting
          name="proxy_type"
          title={t("proxyType")}
          options={(daemonConfigField("proxy_type")?.options ?? []).map((key) => ({ key, label: key.toUpperCase() }))}
        />
        <CheckedTextBox name="proxy_host" title={t("proxyHost")} kind="url" placeholder={t("proxyHostPlaceholder")} draft={address} />
        <CheckedTextBox name="proxy_port" title={t("proxyPort")} kind="number" placeholder={t("proxyPortPlaceholder")} draft={port} />
        <CheckedTextBox name="proxy_username" title={t("proxyUsername")} kind="code" placeholder={t("proxyUsernamePlaceholder")} draft={username} />
        <SecretText name="proxy_password" title={t("proxyPassword")} draft={password} />
        <TextSetting
          name="proxy_no_list"
          title={t("setProxyNoList")}
          description={t("setProxyNoListDesc")}
          placeholder={t("proxyNoListPlaceholder")}
          kind="code"
        />
        <ConnectionTest
          disabled={manualEndpoint(settings.text("proxy_type"), address.shown(), port.shown()) === ""}
          prepare={commitDrafts}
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
    </HostSettingsPage>
  );
}

function ConnectionTest(props: {
  request: () => ProxyTestRequest;
  disabled?: boolean;
  /** 测试前写入页面上还没提交的内容；返回 false 时不测。 */
  prepare?: () => boolean;
}): JSX.Element {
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
    if (props.prepare?.() === false) return;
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
      title={t("setProxyTestConnection")}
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

/** 有没有可以单独指定代理的协议。 */
export const hasProtocols = (): boolean =>
  hostHas("proxy_protocol_http") || settingsParts("proxyProtocols", "rows").length > 0;

export function ProxyProtocolsPage(): JSX.Element {
  return (
    <HostSettingsPage title={t("setSubProxyProtocols")}>
      <Section title={t("setSecProtocolProxy")} description={t("setSecProtocolProxyDesc")} footer={t("proxyRuleProxyUrlHint")}>
        <If when={hostHas("proxy_protocol_http")}>
          <Each of={PROTOCOLS}>{(entry) => <ProtocolProxy name={entry()[0]} title={entry()[1]} />}</Each>
        </If>
        <Parts slot="rows" />
      </Section>
      <Parts slot="sections" />
    </HostSettingsPage>
  );
}

/** 别的域登记到这一页的条目。 */
function Parts(props: { slot: string }): JSX.Element {
  return (
    <Each of={settingsParts("proxyProtocols", props.slot)}>
      {(part) => {
        const Part = part().component;
        return <Part />;
      }}
    </Each>
  );
}
