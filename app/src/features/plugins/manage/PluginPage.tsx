// 一个已安装插件（路由 `plugin`）：状态与原因、主操作、启停、设置、登录、权限与访问的网站、
// 解析冲突、分类规则库、云同步、操作记录与反馈、卸载。
import type { JSX } from "nsh";
import { computed, signal, untracked, View } from "nsh";
import { type MessageKey, t, translate } from "../../../i18n";
import { pluginDiagnostic, riskOf, yankedLabelKey } from "../../../shared/plugins";
import { activeSettingsViewOf, activityViews, hasPluginSettings, windowViews } from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { openOutside, router, usePageActive, usePageHost, useClosePage } from "../../../shell";
import { LOCAL_HOST_ID } from "../../../bridge";
import { Banner, Button, Card, EmptyState, Icon, Row, Section, StatusDot, Text } from "../../../ui";
import { HostSettings } from "../../settings/HostSettings";
import { HostSettingsPage } from "../../settings/services/rows";
import { createEdits } from "../../sync/data";
import { marketOf, type HostMarket } from "../market/store";
import { MissingComponents } from "../market/Missing";
import { paletteCommands } from "../view/commands";
import { oneLine } from "../view/text";
import { setPluginEnabled, uninstallPlugin } from "./actions";
import { pluginFailureText } from "./errors";
import { openPluginFeedback } from "./feedback";
import { PermissionList, RiskBadge } from "./permissions";
import { PluginArchiveRules } from "./PluginArchiveRules";
import { PluginConflicts } from "./PluginConflicts";
import { phonePageScripts } from "./phoneScripts";
import { PluginLogin } from "./PluginLogin";
import { PluginSettings } from "./PluginSettings";
import { PluginSync } from "./PluginSync";
import { findPlugin, pageScriptSites, pluginIcon, pluginName, pluginState, STATE_LABELS, STATE_TONES } from "./state";

export function PluginRoute(props: { params: { identity: string } }): JSX.Element {
  return <HostSettings title={t("settingsCatPlugins")}>{() => <PluginPage identity={untracked(() => props.params.identity)} />}</HostSettings>;
}

function PluginPage(props: { identity: string }): JSX.Element {
  const host = usePageHost();
  const identity = untracked(() => props.identity);
  const market = marketOf(host);
  market.follow(usePageActive());
  const plugin = computed(() => findPlugin(host.data, identity));
  return (
    <If
      when={plugin()}
      else={
        <HostSettingsPage title={t("settingsCatPlugins")}>
          <EmptyState icon="package-2" title={t("appPluginNotInstalled", { host: host.name() })} />
        </HostSettingsPage>
      }
    >
      {(current) => <Loaded plugin={current() as PluginDto} market={market} />}
    </If>
  );
}

function Loaded(props: { plugin: PluginDto; market: HostMarket }): JSX.Element {
  const host = usePageHost();
  const identity = untracked(() => props.plugin.identity);
  // 装在别的主机上的插件不在这部手机的浏览器里运行，不给开关。
  const phone = host.hostId === LOCAL_HOST_ID ? (phonePageScripts() ?? undefined) : undefined;
  const close = useClosePage();
  const state = () => pluginState(props.plugin);
  const failed = () => props.plugin.loadStatus === "Failed";
  const update = () => props.market.updateFor(props.plugin);
  const views = computed(() => [...activityViews([props.plugin]), ...windowViews([props.plugin])]);
  // 有界面的插件，命令在界面的「更多」里。
  const commands = computed(() => (views().length > 0 ? [] : paletteCommands(host, props.plugin)));
  const settingsView = () => activeSettingsViewOf(props.plugin);
  const openView = (view: string) => router.push({ name: "pluginView", identity, view });
  const edits = createEdits(host, { describe: (error) => pluginFailureText(error, host.name()) });
  const removing = signal(false);
  const uninstall = async () => {
    if (untracked(removing)) return;
    removing.set(true);
    try {
      if (await uninstallPlugin(host, untracked(() => props.plugin))) close();
    } finally {
      removing.set(false);
    }
  };
  const asking = signal(false);
  /** 查仓库地址要等网络。 */
  const report = async () => {
    if (untracked(asking)) return;
    asking.set(true);
    try {
      await openPluginFeedback(untracked(() => props.plugin));
    } finally {
      asking.set(false);
    }
  };
  return (
    <HostSettingsPage title={pluginName(props.plugin)}>
      <Summary plugin={props.plugin} market={props.market} />

      <If when={state() === "consent" || update() !== undefined || views().length === 1}>
        <View class="gap-2 self-stretch">
          <If when={state() === "consent"}>
            <Button block label={t("pluginConsentButton")} disabled={host.data.readonly()} onPress={() => router.present({ name: "pluginConsent", identity })} testID="plugin-authorize" />
          </If>
          <If when={update()}>
            {(entry) => (
              <Button
                block
                variant={state() === "consent" ? "tonal" : "primary"}
                label={t("marketUpdateButton")}
                busy={props.market.installing().has(identity)}
                disabled={host.data.readonly()}
                onPress={() => props.market.requestUpdate(untracked(entry))}
                testID="plugin-update"
              />
            )}
          </If>
          <If when={state() !== "consent" && views().length === 1}>
            <Button
              block
              variant={update() === undefined ? "primary" : "tonal"}
              label={t("setOpen")}
              onPress={() => openView(untracked(() => views()[0]!.view.id))}
              testID="plugin-open"
            />
          </If>
        </View>
      </If>

      <If when={views().length > 1}>
        <Section testID="plugin-views">
          <Each of={views()} key={(ref) => ref.view.id}>
            {(ref) => (
              <Row
                title={oneLine(ref().view.title || ref().pluginName)}
                titleLines={2}
                icon="app-window"
                onPress={() => openView(untracked(() => ref().view.id))}
                testID={`plugin-open-${ref().view.id}`}
              />
            )}
          </Each>
        </Section>
      </If>

      <If when={commands().length > 0}>
        <Section testID="plugin-commands">
          <Each of={commands()} key={(command) => command.id}>
            {(command) => (
              <Row
                title={command().label}
                titleLines={2}
                busy={command().busy()}
                disabled={host.data.readonly()}
                onPress={() => untracked(command).run()}
                testID={`plugin-command-${command().id}`}
              />
            )}
          </Each>
        </Section>
      </If>

      <Section>
        <Row
          title={t("appPluginEnabled")}
          toggle={{
            checked: !failed() && edits.value("enabled", props.plugin.enabled),
            onChange: (on) => void edits.set("enabled", on, () => setPluginEnabled(host, identity, on)),
          }}
          readOnly={host.data.readonly() || failed() || state() === "consent"}
          error={edits.error("enabled")}
          testID="plugin-enabled"
        />
      </Section>

      <If when={!failed() && hasPluginSettings(props.plugin)}>
        <If when={settingsView()}>
          {(view) => (
            <Section>
              <Row title={t("pluginSettingsViewTab")} icon="settings" onPress={() => openView(untracked(() => view().id))} testID="plugin-settings-view" />
            </Section>
          )}
        </If>
        <If when={props.plugin.settings.length > 0}>
          <PluginSettings plugin={props.plugin} />
        </If>
      </If>

      {/* 登录要运行插件的脚本，而且打开这一页就会查一次状态。 */}
      <If when={state() === "running" && props.plugin.authSupported}>
        <PluginLogin plugin={props.plugin} />
      </If>

      <PermissionList
        permissions={props.plugin.permissions}
        hosts={props.plugin.networkHosts}
        pageScriptHosts={pageScriptSites(props.plugin)}
        pageScriptControl={phone && (() => <phone.Control plugin={props.plugin} />)}
      />

      <PluginConflicts plugin={props.plugin} />

      <If when={props.plugin.contributions.archiveRules}>
        <PluginArchiveRules plugin={props.plugin} />
      </If>

      <PluginSync plugin={props.plugin} />

      <Section>
        <Row
          title={t("pluginActivityTitle")}
          icon="history"
          onPress={() => router.push({ name: "settings", page: "pluginAudit", focus: identity })}
          testID="plugin-activity"
        />
        <Row
          title={t("plugFeedbackTitle")}
          description={t("appPluginFeedbackHint")}
          icon="message-square"
          accessory="external"
          busy={asking()}
          onPress={() => void report()}
          testID="plugin-feedback"
        />
      </Section>

      <About plugin={props.plugin} />

      <Button
        block
        variant="destructive"
        label={t("pluginUninstallTooltip")}
        busy={removing()}
        disabled={host.data.readonly()}
        onPress={() => void uninstall()}
        testID="plugin-uninstall"
      />
    </HostSettingsPage>
  );
}

/** 名称、版本与作者、状态与原因、描述。 */
function Summary(props: { plugin: PluginDto; market: HostMarket }): JSX.Element {
  const identity = untracked(() => props.plugin.identity);
  const state = () => pluginState(props.plugin);
  props.market.showsFailure(() => identity, usePageActive());
  // 清单读不出来时没有版本号。
  const byline = () => [props.plugin.version && `v${props.plugin.version}`, props.market.authorOf(identity)].filter(Boolean).join(" · ");
  const diagnostic = () => {
    const known = pluginDiagnostic(props.plugin.loadDetail);
    return known === null ? t("pluginDiagnosticLoadFailed") : translate(known.key as MessageKey, known.params);
  };
  const yanked = () => {
    const mark = props.market.yankedFor(props.plugin);
    if (mark === null) return null;
    const key = yankedLabelKey(mark);
    return t("pluginInstalledVersionYanked", { label: key === null ? mark : t(key as MessageKey) });
  };
  return (
    <View class="gap-3 self-stretch" testID="plugin-summary">
      <Card padding="md">
        <View class="flex-row items-center gap-3">
          <Icon name={pluginIcon(props.plugin)} size={32} tone="muted" />
          <View class="min-w-0 flex-1 gap-0.5">
            <Text variant="heading" lines={3}>
              {pluginName(props.plugin)}
            </Text>
            <Text variant="meta" tone="muted" lines={2}>
              {byline()}
            </Text>
          </View>
        </View>
        <View class="flex-row flex-wrap items-center gap-2">
          <StatusDot status={STATE_TONES[state()]} />
          <Text variant="meta" testID="plugin-state">
            {t(STATE_LABELS[state()])}
          </Text>
          <RiskBadge risk={riskOf(props.plugin.permissions)} />
        </View>
        <If when={props.market.updateFor(props.plugin)}>
          {(entry) => (
            <Text variant="meta" tone="primary">
              {t("pluginUpdateAvailable", { version: entry().version })}
            </Text>
          )}
        </If>
        <If when={props.plugin.description}>
          <Text selectable>{props.plugin.description}</Text>
        </If>
      </Card>
      <If when={props.plugin.loadStatus === "Failed"}>
        <Banner tone="error" title={diagnostic()} />
      </If>
      <If when={yanked()}>{(message) => <Banner tone="warning" title={message()} />}</If>
      <If when={props.market.failure(identity)}>{(message) => <Banner tone="error" title={message()} />}</If>
      <If when={props.market.outcome(identity)}>{(outcome) => <MissingComponents names={outcome().missing} />}</If>
    </View>
  );
}

function About(props: { plugin: PluginDto }): JSX.Element {
  const homepage = () => (/^https?:\/\//i.test(props.plugin.homepage) ? props.plugin.homepage : null);
  return (
    <Section title={t("pluginDetailInfo")} testID="plugin-info">
      <Row title={t("pluginDetailIdentity")} description={props.plugin.identity} />
      <If when={homepage()}>
        {(url) => <Row title={t("pluginDetailHomepage")} description={url()} accessory="external" onPress={() => void openOutside(untracked(url))} />}
      </If>
    </Section>
  );
}
