// 诊断与日志 > 日志（crates/settings/src/sections/doctor.rs `logs_section`）。「打开日志目录」是桌面专属。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import { byteUnit } from '../../../../lib/fileSizeUnits'
import { exportLogs, useRpcSelector } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { useFileSizeUnits } from '../../../../lib/useFileSizeUnits'
import { Button, toast } from '../../../../ui'
import { DaemonNumberRow, PrefDropdownRow, SettingsRow, SettingsSection, useSettingsReadOnly } from '../../kit'

const HOST_LOG_LEVEL_PREF = 'diagnostics.log_level'

function HostLogLevelRow() {
  const t = useT()
  const level = useRpcSelector((state) => state.snapshot?.preferences.values[HOST_LOG_LEVEL_PREF])
  const options = [
    { value: 'auto', label: t('diagnosticsLogLevelAuto') },
    { value: 'debug', label: t('diagnosticsLogLevelDebug') },
    { value: 'info', label: t('diagnosticsLogLevelInfo') },
    { value: 'warn', label: t('diagnosticsLogLevelWarn') },
    { value: 'error', label: t('diagnosticsLogLevelError') },
  ]
  // Supporting hosts publish the value even when it is set to Automatic.
  if (!options.some(({ value }) => value === level)) return null
  return <PrefDropdownRow prefKey={HOST_LOG_LEVEL_PREF} fallback="auto" name="DiagnosticsLogLevel" options={options} immediate />
}

function ExportRow() {
  const t = useT()
  const disabled = useSettingsReadOnly()
  const [busy, setBusy] = useState(false)
  const exportNow = async () => {
    if (busy) return
    setBusy(true)
    try {
      await exportLogs()
    } catch (error) {
      toast.error(rpcErrorText(error, t), t('logExportFailed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <SettingsRow title={t('setLogExportButton')} description={t('logExportDesc')}>
      <div className="flex desktop:justify-end">
        <Button variant="primary" loading={busy} disabled={disabled} onClick={() => void exportNow()}>
          {t('setExport')}
        </Button>
      </div>
    </SettingsRow>
  )
}

export function LogsSection() {
  const t = useT()
  const units = useFileSizeUnits()
  return (
    <SettingsSection title={t('setSecLogs')}>
      <ExportRow />
      <HostLogLevelRow />
      <DaemonNumberRow configKey="log_max_size_mb" name="LogMaxSize" unit={byteUnit(2, units)} />
    </SettingsSection>
  )
}
