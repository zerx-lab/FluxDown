// 网站（crates/settings/src/sections/sites.rs）：默认 User-Agent、限制连接数的网站；
// 按网站设置 User-Agent、登录信息、附加请求头各为一个子页。旧版后台服务没有对应配置时入口与子页一起隐藏。

import { useCallback, useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc, useConfigValue } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { parseSiteRequestHeaders, SITE_REQUEST_HEADERS_KEY } from '../../../../lib/siteRequestHeaders'
import { parseSiteUserAgentRules, SITE_USER_AGENT_RULES_KEY } from '../../../../lib/siteUserAgentRules'
import { Button, toast } from '../../../../ui'
import { SettingsPage, SettingsRow, SettingsSection, SubpageRow, settingText, subpageTitle, useSettingsReadOnly } from '../../kit'
import type { SettingsSubpageDef } from '../../kit'
import { SiteAuthClearButton, SiteAuthGroup } from './SiteAuthGroup'
import { AddSiteHeadersRuleButton, SiteRequestHeadersGroup } from './SiteRequestHeadersGroup'
import { AddSiteUserAgentRuleButton, SiteUserAgentRulesRow, UserAgentRow } from './UserAgentField'
import { useSiteAuth } from './useSiteAuth'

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
  const uaRules = useConfigValue(SITE_USER_AGENT_RULES_KEY)
  const headerRules = useConfigValue(SITE_REQUEST_HEADERS_KEY)
  const auth = useSiteAuth()
  const rulesValue = (count: number) => (count === 0 ? t('setValueUnset') : t('setValueRules', { n: count }))
  // 首次读取未返回前入口当前值留空。
  const authValue =
    auth.entries === null ? undefined : auth.entries.length === 0 ? t('setValueUnset') : t('setValueSites', { n: auth.entries.length })

  const subpages: SettingsSubpageDef[] = []
  if (uaRules !== undefined) {
    subpages.push({
      id: 'ua',
      label: subpageTitle(t, 'SiteUa'),
      action: <AddSiteUserAgentRuleButton />,
      content: (
        <SettingsSection subtitle={t('setSubSiteUaNote')}>
          <SiteUserAgentRulesRow />
        </SettingsSection>
      ),
    })
  }
  subpages.push({
    id: 'auth',
    label: subpageTitle(t, 'SiteAuth'),
    action: <SiteAuthClearButton auth={auth} />,
    content: <SiteAuthGroup auth={auth} />,
  })
  if (headerRules !== undefined) {
    subpages.push({
      id: 'headers',
      label: subpageTitle(t, 'SiteHeaders'),
      action: <AddSiteHeadersRuleButton disabled={readOnly} />,
      content: <SiteRequestHeadersGroup disabled={readOnly} />,
    })
  }

  return (
    <SettingsPage title={t('setPageSites')} subpages={subpages}>
      <SettingsSection title={t('setSecIdentity')} wide>
        <UserAgentRow />
        {uaRules !== undefined ? <SubpageRow tab="ua" name="SiteUa" value={rulesValue(parseSiteUserAgentRules(uaRules)?.length ?? 0)} /> : null}
      </SettingsSection>
      <SettingsSection title={t('setSecAccess')}>
        <SubpageRow tab="auth" name="SiteAuth" value={authValue} />
        {headerRules !== undefined ? (
          <SubpageRow tab="headers" name="SiteHeaders" value={rulesValue(parseSiteRequestHeaders(headerRules)?.length ?? 0)} />
        ) : null}
        <ConnPolicyRow />
      </SettingsSection>
    </SettingsPage>
  )
}
