import { useRpcSelector } from '../../../../lib/rpc'

/** 插件宿主版本：市场按它判断 `minAppVersion`（SPA 内嵌在 agent 里，即握手版本）。 */
export function useHostVersion(): string {
  return useRpcSelector((state) => state.hello?.serviceVersion ?? '')
}
