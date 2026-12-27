// 已保存的站点 HTTP Basic 凭据（crates/settings/src/sections/site_auth.rs）：只列站点与用户名，可逐条删除或全部清除。

import { User } from 'lucide-react'
import { useT } from '../../../../i18n'
import { Button, EmptyState } from '../../../../ui'
import { SettingsCustomRow, SettingsSection } from '../../kit'
import { CLEAR_ALL } from './useSiteAuth'
import type { SiteAuthState } from './useSiteAuth'

/** 页标题右侧的「全部清除」。 */
export function SiteAuthClearButton({ auth }: { auth: SiteAuthState }) {
  const t = useT()
  return (
    <Button
      variant="outline"
      loading={auth.busy === CLEAR_ALL}
      disabled={auth.busy !== null || !auth.entries?.length}
      onClick={() => void auth.clear()}
    >
      {t('settingsSiteAuthClearAll')}
    </Button>
  )
}

export function SiteAuthGroup({ auth }: { auth: SiteAuthState }) {
  const t = useT()
  const entries = auth.entries ?? []
  return (
    <SettingsSection subtitle={t('setSubSiteAuthNote')}>
      <SettingsCustomRow>
        {entries.length === 0 ? (
          <EmptyState icon={User} title={t('settingsSiteAuthEmpty')} description={t('setSubSiteAuthDesc')} />
        ) : (
          <ul className="flex flex-col [&>*+*]:border-t [&>*+*]:border-hairline">
            {entries.map((entry) => (
              <li key={entry.site} className="flex items-center justify-between gap-3 py-1">
                <div className="flex min-w-0 flex-col gap-0.5">
                  <span className="truncate text-sm text-foreground" title={entry.site}>
                    {entry.site}
                  </span>
                  <span className="truncate text-xs text-muted-foreground" title={entry.user}>
                    {t('setProxyUsername')} {entry.user}
                  </span>
                </div>
                <Button
                  variant="ghost"
                  className="text-destructive"
                  loading={auth.busy === entry.site}
                  disabled={auth.busy !== null}
                  onClick={() => void auth.remove(entry.site)}
                >
                  {t('delete')}
                </Button>
              </li>
            ))}
          </ul>
        )}
      </SettingsCustomRow>
    </SettingsSection>
  )
}
