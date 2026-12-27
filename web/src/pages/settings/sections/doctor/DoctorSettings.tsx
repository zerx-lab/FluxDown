// 诊断与日志页：下载诊断（主机或单个任务）、环境诊断、日志。

import { useT } from '../../../../i18n'
import { HostDiagnostics } from '../../../../shell/DiagnosticSurface'
import { SettingsCustomRow, SettingsPage, SettingsSection } from '../../kit'
import { EnvironmentDiagnostics } from './EnvironmentDiagnostics'
import { LogsSection } from './LogsSection'

export function DoctorSettings() {
  const t = useT()
  return (
    <SettingsPage title={t('setPageDoctor')}>
      <SettingsSection title={t('downloadDiagTitle')} subtitle={t('webDiagDescription')}>
        <SettingsCustomRow>
          <HostDiagnostics />
        </SettingsCustomRow>
      </SettingsSection>
      <EnvironmentDiagnostics />
      <LogsSection />
    </SettingsPage>
  )
}
