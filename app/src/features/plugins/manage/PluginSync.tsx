// 插件的两个云同步开关（安装与启用、配置）：只在主机开着同步时出现；本机包与开发模式的插件说明为什么不能开。
import type { JSX } from "nsh";
import { untracked } from "nsh";
import { type MessageKey, t } from "../../../i18n";
import type { PluginDto } from "../../../shared/protocol";
import { hasSyncableSettings, PLUGIN_SETTINGS_SCOPE, PLUGINS_SCOPE, pluginSyncKeys, pluginToggleView } from "../../../shared/sync";
import { confirm, usePageActive } from "../../../shell";
import { Row, Section } from "../../../ui";
import { createEdits, type Edits, type SyncData, useSync } from "../../sync/data";

export function PluginSync(props: { plugin: PluginDto }): JSX.Element {
  const sync = useSync();
  sync.scope.follow(usePageActive());
  const edits = createEdits(sync.host);
  const identity = untracked(() => props.plugin.identity);
  const keys = pluginSyncKeys(identity);
  return (
    <If when={sync.syncing()}>
      <Section title={t("cloudSyncTitle")} testID="plugin-sync">
        <SyncRow sync={sync} edits={edits} plugin={props.plugin} member={keys.install} collection={PLUGINS_SCOPE} title={t("syncPluginSyncInstall")} id="install" />
        <If when={hasSyncableSettings(props.plugin.settings)}>
          <SyncRow sync={sync} edits={edits} plugin={props.plugin} member={keys.settings} collection={PLUGIN_SETTINGS_SCOPE} title={t("syncPluginSyncSettings")} id="settings" />
        </If>
      </Section>
    </If>
  );
}

function SyncRow(props: {
  sync: SyncData;
  edits: Edits;
  plugin: PluginDto;
  member: string;
  collection: string;
  title: string;
  id: "install" | "settings";
}): JSX.Element {
  const view = () =>
    pluginToggleView(props.plugin.devMode ? "dev" : props.plugin.origin, props.sync.scope.data(), props.member, props.collection);
  const change = async (next: boolean) => {
    const { edits, sync, member, id } = untracked(() => ({ edits: props.edits, sync: props.sync, member: props.member, id: props.id }));
    const rpc = sync.host.rpc.agent.sync;
    if (!next) {
      await edits.set(id, false, () => rpc.setLocalOnly({ keys: [member], localOnly: true }), sync.scope.reload);
      return;
    }
    // 重新开始同步要先选以哪边为准，免得云端的值无提示盖掉这台主机的。
    const prefer = await confirm({
      title: t("syncPreferTitle"),
      message: t("syncPreferDesc"),
      actions: [
        { id: "cloud", label: t("syncPreferCloud") },
        { id: "local", label: t("syncPreferLocal") },
      ],
    });
    if (prefer === null) return;
    await edits.set(id, true, () => rpc.setLocalOnly({ keys: [member], localOnly: false, prefer }), sync.scope.reload);
  };
  return (
    <Row
      title={props.title}
      description={view().blockedKey === null ? undefined : t(view().blockedKey as MessageKey)}
      toggle={{ checked: props.edits.value(props.id, view().checked), onChange: (on) => void change(on) }}
      error={props.edits.error(props.id)}
      readOnly={props.sync.host.data.readonly() || view().blockedKey !== null}
      disabled={view().loading}
      testID={`plugin-sync-${props.id}`}
    />
  );
}
