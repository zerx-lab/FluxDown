import { useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { GatewayPatchParams, GatewayStatusDto } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { toast } from '../../../../ui'
import { SettingsSwitchRow, settingText, useSettingsReadOnly } from '../../kit'

export type GatewayFlag = 'takeoverEnabled' | 'jsonrpcEnabled' | 'apiEnabled' | 'mcpEnabled' | 'corsEnabled'

/** 本机网关的一个接口开关（API 服务页与「添加下载」的脚本接管共用）。 */
export function GatewayFlagRow({ gateway, flag, name }: { gateway: GatewayStatusDto; flag: GatewayFlag; name: string }) {
  const t = useT()
  const disabled = useSettingsReadOnly()
  const [pending, setPending] = useState<boolean | null>(null)
  const actual = gateway[flag]
  const checked = pending ?? actual
  useEffect(() => setPending(null), [actual])
  return (
    <SettingsSwitchRow
      {...settingText(t, name)}
      checked={checked}
      switchDisabled={disabled}
      onCheckedChange={(next) => {
        setPending(next)
        rpc.agent.gateway.patch({ [flag]: next } as GatewayPatchParams).catch((error: unknown) => {
          setPending(null)
          toast.error(rpcErrorText(error, t))
        })
      }}
    />
  )
}
