// 插件要什么：权限、访问的网站与要运行脚本的网站。授权面板、插件页与市场的安装确认共用。
import type { JSX } from "nsh";
import { View } from "nsh";
import { type MessageKey, t } from "../../../i18n";
import type { PluginRisk } from "../../../shared/protocol";
import { permissionKeys, riskKeys, riskOf } from "../../../shared/plugins";
import { Badge, Icon, type IconName, Row, Section } from "../../../ui";

const ICONS: Readonly<Record<string, IconName>> = {
  desktop: "app-window",
  auth: "key-round",
  tasks: "list-checks",
  browserRules: "scan-line",
  intercept: "zap",
  pageScripts: "code",
  ffmpeg: "film",
  ytdlp: "download",
  background: "moon",
  archive: "folder",
};

/** 风险等级的角标；完全信任用警告色并带图形。 */
export function RiskBadge(props: { risk: PluginRisk }): JSX.Element {
  const full = () => props.risk === "full";
  return (
    <Badge
      label={t(riskKeys(props.risk).label as MessageKey)}
      tone={full() ? "warning" : "neutral"}
      icon={full() ? "triangle-alert" : undefined}
    />
  );
}

export function PermissionList(props: {
  permissions: readonly string[];
  hosts: readonly string[];
  pageScriptHosts: readonly string[];
  /** 列的是新增项（更新时的再次确认）：空的一段整个不画，不说「没有」。 */
  onlyNew?: boolean;
  /** 「页面脚本」一节末尾的控件，如在这部手机上运行的开关。 */
  pageScriptControl?: () => JSX.Element;
}): JSX.Element {
  return (
    <View class="gap-6 self-stretch">
      <If when={!props.onlyNew || props.permissions.length > 0}>
        <Section
          title={t("pluginDetailPermissions")}
          footer={riskOf(props.permissions) === "full" ? t("pluginConsentFullTrustWarning") : undefined}
          testID="plugin-permissions"
        >
          <If when={props.permissions.length === 0}>
            <Row title={t("pluginRiskTooltipStandard")} icon="shield-check" />
          </If>
          <Each of={[...props.permissions]} key={(permission) => permission}>
            {(permission) => {
              const keys = () => permissionKeys(permission());
              const full = () => riskOf([permission()]) === "full";
              return (
                <Row
                  title={keys() ? t(keys()!.name as MessageKey) : permission()}
                  description={t((keys()?.desc ?? "pluginPermUnknownDesc") as MessageKey)}
                  leading={<Icon name={ICONS[permission()] ?? "shield"} tone={full() ? "warning" : "muted"} />}
                  trailing={full() ? <RiskBadge risk="full" /> : undefined}
                  testID={`plugin-permission-${permission()}`}
                />
              );
            }}
          </Each>
        </Section>
      </If>
      <If when={!props.onlyNew || props.hosts.length > 0}>
        <Section title={t("pluginConsentNetworkHosts")} testID="plugin-hosts">
          <If when={props.hosts.length === 0}>
            <Row title={t("pluginConsentNoNetworkHosts")} />
          </If>
          <Each of={[...props.hosts]} key={(host) => host}>
            {(host) => <Row title={host()} icon="globe" />}
          </Each>
        </Section>
      </If>
      <If when={props.pageScriptHosts.length > 0}>
        <Section title={t("pluginConsentPageScripts")} testID="plugin-page-scripts">
          <Each of={[...new Set(props.pageScriptHosts)]} key={(match) => match}>
            {(match) => <Row title={match()} icon="code" />}
          </Each>
          {props.pageScriptControl?.()}
        </Section>
      </If>
    </View>
  );
}
