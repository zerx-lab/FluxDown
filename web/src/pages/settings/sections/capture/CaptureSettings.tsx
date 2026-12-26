// 下载接管（crates/settings/src/sections/capture.rs）：浏览器扩展与脚本接管。
// 扩展安装状态检测 / 一键安装、脚本代码复制、剪贴板监听与默认打开方式是桌面专属。

import { useT } from '../../../../i18n'
import { useAgent } from '../../../../lib/rpc'
import { Button } from '../../../../ui'
import { SettingsPage, SettingsRow, SettingsSection } from '../../kit'
import { GatewayFlagRow } from '../api/GatewayFlagRow'

/** 顺序与商店地址同 `fluxdown_protocol::browser_extension::BrowserKind`。 */
const BROWSERS = [
  { name: 'Chrome', url: 'https://chromewebstore.google.com/detail/fluxdown/meleenglfggcmcajknpeeeiobnpfmahc' },
  { name: 'Edge', url: 'https://microsoftedge.microsoft.com/addons/detail/fluxdown/nglkkjbogjghekbhhcnccnpfedjbdhhd' },
  { name: 'Firefox', url: 'https://addons.mozilla.org/firefox/addon/fluxdown/' },
] as const

export function CaptureSettings() {
  const t = useT()
  const gateway = useAgent((snapshot) => snapshot.gateway, null)
  return (
    <SettingsPage title={t('setPageCapture')}>
      <SettingsSection title={t('setSecBrowser')}>
        {BROWSERS.map((browser) => (
          <SettingsRow key={browser.name} title={browser.name}>
            <div className="flex desktop:justify-end">
              <Button aria-label={`${browser.name} · ${t('browserExtensionOpenStore')}`} onClick={() => window.open(browser.url, '_blank', 'noopener,noreferrer')}>
                {t('browserExtensionOpenStore')}
              </Button>
            </div>
          </SettingsRow>
        ))}
        {gateway ? <GatewayFlagRow gateway={gateway} flag="takeoverEnabled" name="ApiServiceTakeover" /> : null}
      </SettingsSection>
    </SettingsPage>
  )
}
