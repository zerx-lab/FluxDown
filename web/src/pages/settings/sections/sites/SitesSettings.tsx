// 网站（crates/settings/src/sections/sites.rs）：默认 User-Agent、限制连接数的网站；
// 按网站设置 User-Agent、登录信息、附加请求头各为一个子页。旧版后台服务没有对应配置时子页隐藏。

import { useCallback, useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc, useConfigValue } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { SITE_REQUEST_HEADERS_KEY } from '../../../../lib/siteRequestHeaders'
import { SITE_USER_AGENT_RULES_KEY } from '../../../../lib/siteUserAgentRules'
import { Button, toast } from '../../../../ui'
import { SettingsPage, SettingsRow, SettingsSection, settingText, useSettingsReadOnly } from '../../kit'
import { SiteAuthGroup } from './SiteAuthGroup'
import { SiteRequestHeadersGroup } from './SiteRequestHeadersGroup'
import { SiteUserAgentRulesRow, UserAgentRow } from './UserAgentField'

/** 后台服务记住的连接数上限（被网站以 403 / 429 拒绝后学到的）。 */
function ConnPolicyRow() {
  const t = useT()
  const readOnly = useSettingsReadOnly()
  const [count, setCount] = useState<number | null>(null)
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    let cancelled = false
    rpc.daemon.config
      .connPolicy()
      .then((summary) => {
        if (!cancelled) setCount(summary.domainCount)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])
  const clear = useCallback(async () => {
    setBusy(true)
    try {
      const summary = await rpc.daemon.config.clearConnPolicy()
      setCount(summary.domainCount)
    } catch (err) {
      toast.error(rpcErrorText(err, t))
    } finally {
      setBusy(false)
    }
  }, [t])
  const shown = count ?? 0
  return (
    <SettingsRow
      {...settingText(t, 'ConnPolicyCache')}
      description={shown === 0 ? t('connPolicyCacheEmpty') : t('setConnPolicyCount', { n: shown })}
    >
      <Button variant="outline" loading={busy} disabled={busy || shown === 0 || readOnly} onClick={() => void clear()}>
        {t('connPolicyCacheClear')}
      </Button>
    </SettingsRow>
  )
}

export function SitesSettings() {
  const t = useT()
  const readOnly = useSettingsReadOnly()
  const hasUaRules = useConfigValue(SITE_USER_AGENT_RULES_KEY) !== undefined
  const hasHeaderRules = useConfigValue(SITE_REQUEST_HEADERS_KEY) !== undefined
  const tabs = [
    {
      id: 'main',
      label: t('setPageSites'),
      content: (
        <>
          <SettingsSection title={t('setSecIdentity')}>
            <UserAgentRow />
          </SettingsSection>
          <SettingsSection title={t('setSecAccess')}>
            <ConnPolicyRow />
          </SettingsSection>
        </>
      ),
    },
  ]
  if (hasUaRules) {
    tabs.push({
      id: 'ua',
      label: t('setSubSiteUaTitle'),
      content: (
        <SettingsSection subtitle={t('setSubSiteUaNote')}>
          <SiteUserAgentRulesRow />
        </SettingsSection>
      ),
    })
  }
  tabs.push({ id: 'auth', label: t('setSubSiteAuth'), content: <SiteAuthGroup /> })
  if (hasHeaderRules) tabs.push({ id: 'headers', label: t('setSubSiteHeaders'), content: <SiteRequestHeadersGroup disabled={readOnly} /> })
  return <SettingsPage title={t('setPageSites')} tabs={tabs} />
}
