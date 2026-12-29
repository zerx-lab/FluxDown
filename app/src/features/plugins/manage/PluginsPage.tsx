// 设置 > 系统 >「插件」：插件声明的页面、已安装列表（需要处理的在前）与子页入口。
import type { JSX } from "nsh";
import { computed, untracked, View } from "nsh";
import { t } from "../../../i18n";
import { activityViews } from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { router, usePageActive, usePageHost } from "../../../shell";
import { Icon, Row, Section, Switch } from "../../../ui";
import { SubpageRow } from "../../settings/PageRow";
import { HostSettingsPage } from "../../settings/services/rows";
import { createEdits, type Edits } from "../../sync/data";
import { type HostMarket, marketOf } from "../market/store";
import { oneLine } from "../view/text";
import { setPluginEnabled } from "./actions";
import { pluginFailureText } from "./errors";
import { installedPlugins, pluginIcon, pluginName, pluginState, STATE_LABELS } from "./state";

export function PluginsPage(): JSX.Element {
  const host = usePageHost();
  const market = marketOf(host);
  market.follow(usePageActive());
  const edits = createEdits(host, { describe: (error) => pluginFailureText(error, host.name()) });
  const activity = computed(() => activityViews(installedPlugins(host.data)));
  /** 等授权、加载失败和有更新的排在最前，其余保持主机给的次序。 */
  const rows = computed(() => {
    const urgent = (plugin: PluginDto) => {
      const state = pluginState(plugin);
      return state === "consent" || state === "failed" || market.updateFor(plugin) !== undefined ? 0 : 1;
    };
    return [...installedPlugins(host.data)].sort((left, right) => urgent(left) - urgent(right));
  });

  return (
    <HostSettingsPage title={t("settingsCatPlugins")}>
      <If when={activity().length > 0}>
        <Section testID="plugin-pages">
          <Each of={activity()} key={(ref) => `${ref.identity}\n${ref.view.id}`}>
            {(ref) => (
              <Row
                title={oneLine(ref().view.title || ref().pluginName)}
                titleLines={2}
                description={oneLine(ref().pluginName) || undefined}
                icon="app-window"
                onPress={() => router.push({ name: "pluginView", ...untracked(() => ({ identity: ref().identity, view: ref().view.id })) })}
                testID={`plugin-page-${ref().identity}-${ref().view.id}`}
              />
            )}
          </Each>
        </Section>
      </If>
      <Section title={t("pluginSectionInstalled")} testID="plugins-installed">
        <If when={rows().length > 0} else={<Row title={t("pluginsEmpty")} testID="plugins-empty" />}>
          <View class="self-stretch">
            <Each of={rows()} key={(plugin) => plugin.identity}>
              {(plugin, index) => <PluginRow plugin={plugin()} market={market} edits={edits} first={index() === 0} />}
            </Each>
          </View>
        </If>
      </Section>
      <Section>
        <SubpageRow page="pluginMarket" />
        <SubpageRow page="pluginSites" />
        <SubpageRow page="pluginComponents" />
        <SubpageRow page="pluginAudit" />
      </Section>
    </HostSettingsPage>
  );
}

function PluginRow(props: { plugin: PluginDto; market: HostMarket; edits: Edits; first: boolean }): JSX.Element {
  const host = usePageHost();
  const identity = untracked(() => props.plugin.identity);
  const name = () => pluginName(props.plugin);
  const state = () => pluginState(props.plugin);
  const status = () => {
    const update = props.market.updateFor(props.plugin);
    const label = t(STATE_LABELS[state()]);
    return update === undefined ? label : `${label} · ${t("pluginUpdateAvailable", { version: update.version })}`;
  };
  const toggle = (on: boolean) => void props.edits.set(identity, on, () => setPluginEnabled(host, identity, on));
  return (
    <Row
      title={name()}
      titleLines={2}
      description={status()}
      leading={<Icon name={pluginIcon(props.plugin)} tone="muted" />}
      separator={!props.first}
      control={
        <Switch
          checked={state() !== "failed" && props.edits.value(identity, props.plugin.enabled)}
          onChange={toggle}
          accessibilityLabel={`${t("appPluginEnabled")}: ${name()}`}
          disabled={host.data.readonly() || state() === "consent" || state() === "failed"}
          testID={`plugin-switch-${identity}`}
        />
      }
      error={props.edits.error(identity)}
      onPress={() => router.push({ name: "plugin", identity })}
      testID={`plugin-row-${identity}`}
    />
  );
}
