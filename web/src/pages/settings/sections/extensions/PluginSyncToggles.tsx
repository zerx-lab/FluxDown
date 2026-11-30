// 插件详情里的两个云同步开关：「在其他设备同步此插件」（安装 + 启用）与「同步其配置」。
// 成员键 = 范围键 + `.` + sha256(identity) 前 24 位十六进制（`lib/syncMember.ts`，与 Rust `member_key` 同算法）。
// 本机包 / 开发模式的插件没有云端成员，开关置灰并说明原因。

import { useT } from '../../../../i18n'
import type { PluginDto } from '../../../../lib/rpc'
import { useSyncAccess, useSyncScope } from '../../../../lib/syncData'
import { PLUGINS_SCOPE, PLUGIN_SETTINGS_SCOPE } from '../../../../lib/syncMember'
import { Switch } from '../../../../ui'
import { useSyncToggle } from '../account/SyncPreferDialog'
import { hasSyncableSettings, pluginSyncKeys, pluginToggleView } from '../account/syncScope'
import type { PluginToggleView } from '../account/syncScope'

function ToggleRow({ label, view, disabled, onChange }: { label: string; view: PluginToggleView; disabled: boolean; onChange: (checked: boolean) => void }) {
  const t = useT()
  return (
    <div className="flex w-full items-center gap-3">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="break-words text-sm text-foreground">{label}</div>
        {view.blockedKey ? <div className="break-words text-xs text-muted-foreground">{t(view.blockedKey)}</div> : null}
      </div>
      <Switch checked={view.checked} disabled={disabled || view.loading || view.blockedKey !== null} onCheckedChange={onChange} aria-label={label} />
    </div>
  )
}

export function PluginSyncToggles({ plugin }: { plugin: PluginDto }) {
  const t = useT()
  const { active, readOnly } = useSyncAccess()
  const scope = useSyncScope()
  const { toggle, dialog } = useSyncToggle()
  if (!active) return null

  const keys = pluginSyncKeys(plugin.identity)
  const origin = plugin.devMode ? 'dev' : plugin.origin
  const install = pluginToggleView(origin, scope.data, keys.install, PLUGINS_SCOPE)
  const settings = pluginToggleView(origin, scope.data, keys.settings, PLUGIN_SETTINGS_SCOPE)
  return (
    <>
      <div className="pt-2 text-caption font-medium text-text-tertiary">{t('cloudSyncTitle')}</div>
      <ToggleRow
        label={t('syncPluginSyncInstall')}
        view={install}
        disabled={readOnly}
        onChange={(checked) => toggle({ keys: [keys.install], localOnly: !checked, names: [plugin.name] })}
      />
      {hasSyncableSettings(plugin.settings) ? (
        <ToggleRow
          label={t('syncPluginSyncSettings')}
          view={settings}
          disabled={readOnly}
          onChange={(checked) => toggle({ keys: [keys.settings], localOnly: !checked, names: [plugin.name] })}
        />
      ) : null}
      {dialog}
    </>
  )
}
