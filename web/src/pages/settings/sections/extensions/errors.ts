// 扩展页的错误文案映射（与 GPUI `error_text` 一致）。

import type { TFunction } from '../../../../i18n'
import { RpcError } from '../../../../lib/rpc'
import { describeUploadError } from '../../../../lib/rpcErrorText'
import type { PluginFailureDetail } from '../../../../lib/rpc'
import { marketReasonKey, pluginDiagnostic } from './logic'

/**
 * agent 端口不透传服务端 message：有细分原因时按原因给出可操作文案，否则按码映射通用文案。
 * 非 RPC 错误（上传失败等）直接展示其消息。
 */
export function extensionErrorText(t: TFunction, error: unknown): string {
  if (!(error instanceof RpcError)) return describeUploadError(error, t)
  if (error.scriptMessage !== undefined) return error.scriptMessage
  const reasonKey = marketReasonKey(error.reason)
  if (reasonKey) return t(reasonKey)
  // unavailable / timeout 与其余码同走通用文案（`localServiceDisconnected` 带倒计时占位符，不适合行内错误）。
  switch (error.appCode) {
    case 'invalidArgument':
    case 'notFound':
      return t('localServiceInvalidArgument')
    case 'conflict':
      return t('localServiceConflict')
    case 'unsupported':
      return t('settingsUnsupportedOnPlatform')
    default:
      return t('localServiceActionFailed')
  }
}

/** Inline/copyable plugin diagnostics; do not expose generic JS exceptions or daemon messages. */
export function pluginFailureText(t: TFunction, error: unknown): string {
  if (!(error instanceof RpcError)) return t('localServiceActionFailed')
  return pluginDetailText(t, error.data?.pluginDetail) ?? extensionErrorText(t, error)
}

export function pluginLoadFailureText(t: TFunction, detail?: PluginFailureDetail): string {
  return pluginDetailText(t, detail) ?? t('pluginDiagnosticLoadFailed')
}

function pluginDetailText(t: TFunction, detail?: PluginFailureDetail): string | undefined {
  const diagnostic = pluginDiagnostic(detail)
  return diagnostic === null ? undefined : t(diagnostic.key, diagnostic.params)
}
