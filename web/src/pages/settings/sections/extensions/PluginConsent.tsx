// 详情面板的授权区（内容与 GPUI `components/plugin_consent.rs` 对齐）：展示插件请求的全部权限 / 网络主机 /
// 页面脚本与风险。市场安装前确认与「已装插件待授权」共用；`full` 风险需在底栏勾选「我已了解」才能确定。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import type { PluginPageScriptDeclDto, PluginRisk } from '../../../../lib/rpc'
import { Button, CheckRow } from '../../../../ui'
import { Notice, RiskBadge, StatusLine } from './common'
import { HostChips, PageScripts, PermissionRows, PanelSectionTitle } from './PluginOverview'

export interface ConsentView {
  /** 授权区标题（已本地化）。 */
  title: string
  /** 标题下的说明（缺省为 `pluginConsentIntro`）。 */
  intro?: string
  permissions: readonly string[]
  networkHosts: readonly string[]
  /** 页面脚本声明；市场安装前确认不携带。 */
  pageScripts?: readonly PluginPageScriptDeclDto[]
  risk: PluginRisk
  okLabel: string
}

export function ConsentSection({ consent }: { consent: ConsentView }) {
  const t = useT()
  return (
    <div className="flex w-full flex-col gap-2">
      <Notice tone="warning">{t('pluginPanelConsentNotice')}</Notice>
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="min-w-0 break-words text-sm font-medium text-foreground">{consent.title}</h3>
        <RiskBadge risk={consent.risk} />
      </div>
      <p className="whitespace-pre-wrap text-xs text-muted-foreground">{consent.intro ?? t('pluginConsentIntro')}</p>
      <PermissionRows permissions={consent.permissions} />
      <PanelSectionTitle>{t('pluginConsentNetworkHosts')}</PanelSectionTitle>
      <HostChips hosts={consent.networkHosts} />
      {consent.pageScripts && consent.pageScripts.length > 0 ? (
        <>
          <PanelSectionTitle>{t('pluginConsentPageScripts')}</PanelSectionTitle>
          <PageScripts scripts={consent.pageScripts} />
        </>
      ) : null}
      {consent.risk === 'full' ? <StatusLine>{t('pluginConsentFullTrustWarning')}</StatusLine> : null}
      <p className="text-xs text-muted-foreground">{t('pluginConsentNativeNotAudited')}</p>
    </div>
  )
}

/** 授权模式的面板底栏：「我已了解」（仅 full 风险）+ 取消 / 确认。 */
export function ConsentFooter({
  consent,
  loading = false,
  onCancel,
  onOk,
}: {
  consent: ConsentView
  loading?: boolean
  onCancel: () => void
  onOk: () => void
}) {
  const t = useT()
  const [acknowledged, setAcknowledged] = useState(false)
  const full = consent.risk === 'full'
  return (
    <div className="flex flex-wrap items-center justify-end gap-2">
      {full ? (
        <div className="mr-auto min-w-0">
          <CheckRow checked={acknowledged} onCheckedChange={setAcknowledged}>
            {t('pluginConsentAcknowledge')}
          </CheckRow>
        </div>
      ) : null}
      <Button variant="outline" disabled={loading} onClick={onCancel}>
        {t('cancel')}
      </Button>
      <Button variant={full ? 'danger' : 'primary'} loading={loading} disabled={full && !acknowledged} onClick={onOk}>
        {consent.okLabel}
      </Button>
    </div>
  )
}
