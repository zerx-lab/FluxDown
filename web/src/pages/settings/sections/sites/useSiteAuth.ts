// 已保存登录信息的读取与删除：入口行当前值、子页列表与页标题右侧「全部清除」共用一份状态。

import { useEffect, useState } from 'react'
import { useT } from '../../../../i18n'
import { rpc } from '../../../../lib/rpc'
import type { SiteAuthEntryDto } from '../../../../lib/rpc'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { toast } from '../../../../ui'
import { useSettingsReadOnly } from '../../kit'

/** 「全部清除」的进行中标记（其余标记为站点名）。 */
export const CLEAR_ALL = 'clearAll'

export interface SiteAuthState {
  /** `null` = 首次读取未返回。 */
  entries: SiteAuthEntryDto[] | null
  /** 进行中的动作标记：站点名 / `CLEAR_ALL`。 */
  busy: string | null
  remove: (site: string) => Promise<void>
  clear: () => Promise<void>
}

export function useSiteAuth(): SiteAuthState {
  const t = useT()
  const [entries, setEntries] = useState<SiteAuthEntryDto[] | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  // 直接打开本页时连接可能尚未就绪：就绪后再读，不弹连接错误。
  const pending = !useSettingsReadOnly() && entries === null

  useEffect(() => {
    if (!pending) return
    let cancelled = false
    rpc.daemon.siteAuth
      .list()
      .then((list) => {
        if (!cancelled) setEntries(list)
      })
      .catch((error: unknown) => {
        if (cancelled) return
        setEntries([])
        toast.error(rpcErrorText(error, t))
      })
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 仅首次就绪时拉取
  }, [pending])

  const run = async (tag: string, action: () => Promise<SiteAuthEntryDto[]>) => {
    setBusy(tag)
    try {
      setEntries(await action())
    } catch (error) {
      toast.error(rpcErrorText(error, t))
    } finally {
      setBusy(null)
    }
  }

  return {
    entries,
    busy,
    remove: (site: string) => run(site, () => rpc.daemon.siteAuth.delete({ site })),
    clear: () => run(CLEAR_ALL, () => rpc.daemon.siteAuth.clear()),
  }
}
