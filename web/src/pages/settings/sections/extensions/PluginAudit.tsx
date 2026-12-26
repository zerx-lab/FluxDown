// 插件操作记录（对应 GPUI `components/plugin_audit.rs`）：按插件筛选、beforeId 翻页、复制 JSON、二次确认清空。
// 「操作记录」子页用分列表格，详情面板分区用纵向堆叠的行（`compact`）。动作码原样显示不翻译。

import { useCallback, useEffect, useRef, useState } from 'react'
import { useT } from '../../../../i18n'
import { copyText } from '../../../../lib/copy'
import { cn } from '../../../../lib/cn'
import { rpc, useDaemon } from '../../../../lib/rpc'
import type { DaemonSnapshot, PluginAuditEntryDto, PluginDto } from '../../../../lib/rpc'
import { Button, Select, toast } from '../../../../ui'
import { extensionErrorText } from './errors'
import { pluginDisplayName } from './logic'

const EMPTY_PLUGINS: PluginDto[] = []
const selectPlugins = (daemon: DaemonSnapshot) => daemon.plugins
/** Select 不接受空字符串值：用哨兵表示「全部插件」。 */
const ALL = '*'
const PAGE_SIZE = 200

const OUTCOME_CLASS: Record<string, string> = {
  denied: 'text-warning',
  error: 'text-destructive',
}

const COLUMNS = ['pluginAuditColTime', 'pluginAuditColOrigin', 'pluginAuditColAction', 'pluginAuditColTarget', 'pluginAuditColOutcome', 'pluginAuditColDetail']

/** `initialIdentity`：打开时预选的插件（缺省 = 全部）。 */
export function PluginAudit({ initialIdentity, compact = false }: { initialIdentity?: string; compact?: boolean }) {
  const t = useT()
  const plugins = useDaemon(selectPlugins, EMPTY_PLUGINS)
  const [filter, setFilter] = useState(initialIdentity ?? ALL)
  const [entries, setEntries] = useState<PluginAuditEntryDto[]>([])
  const [nextBeforeId, setNextBeforeId] = useState<number | undefined>(undefined)
  const [loading, setLoading] = useState(true)
  const [confirmClear, setConfirmClear] = useState(false)
  const [copied, setCopied] = useState(false)
  // 丢弃筛选切换前发出的过期响应。
  const generation = useRef(0)

  const load = useCallback(
    async (beforeId: number | undefined) => {
      const ticket = ++generation.current
      setLoading(true)
      try {
        const page = await rpc.daemon.plugin.auditList({
          identity: filter === ALL ? undefined : filter,
          beforeId,
          limit: PAGE_SIZE,
        })
        if (ticket !== generation.current) return
        setEntries((current) => (beforeId === undefined ? page.entries : [...current, ...page.entries]))
        setNextBeforeId(page.nextBeforeId)
      } catch (error) {
        if (ticket === generation.current) toast.error(extensionErrorText(t, error))
      } finally {
        if (ticket === generation.current) setLoading(false)
      }
    },
    [filter, t],
  )

  useEffect(() => {
    setEntries([])
    setNextBeforeId(undefined)
    void load(undefined)
  }, [load])

  const clear = async () => {
    if (!confirmClear) {
      setConfirmClear(true)
      return
    }
    setConfirmClear(false)
    try {
      await rpc.daemon.plugin.auditClear({ identity: filter === ALL ? undefined : filter })
      await load(undefined)
    } catch (error) {
      toast.error(extensionErrorText(t, error))
    }
  }

  const copy = () => {
    copyText(JSON.stringify(entries, null, 2))
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1500)
  }

  const options = [
    { value: ALL, label: t('pluginAuditFilterAll') },
    ...plugins.map((plugin) => ({ value: plugin.identity, label: plugin.name })),
  ]
  const showIdentity = filter === ALL

  return (
    <div className="flex w-full flex-col gap-2">
      <div className="flex w-full flex-wrap items-center gap-2">
        <Select className="w-52 max-w-full" value={filter} onValueChange={setFilter} options={options} aria-label={t('pluginAuditFilterAll')} />
        <div className="ml-auto flex flex-wrap items-center gap-2">
          <Button variant="outline" disabled={entries.length === 0} onClick={copy}>
            {copied ? t('pluginAuditCopied') : t('pluginAuditCopyJson')}
          </Button>
          <Button variant={confirmClear ? 'danger' : 'outline'} disabled={entries.length === 0} onClick={() => void clear()}>
            {confirmClear ? t('pluginAuditClearConfirm') : t('pluginAuditClear')}
          </Button>
        </div>
      </div>
      {entries.length === 0 ? (
        <div className="text-xs text-muted-foreground">{t(loading ? 'pluginCommonLoading' : 'pluginAuditEmpty')}</div>
      ) : compact ? (
        entries.map((entry) => (
          <div key={entry.id} className="flex w-full flex-col gap-0.5">
            <div className="flex items-baseline justify-between gap-2">
              <span className="min-w-0 flex-1 break-words text-sm text-foreground">{entry.action}</span>
              <span className={cn('shrink-0 text-xs', OUTCOME_CLASS[entry.outcome] ?? 'text-muted-foreground')}>{entry.outcome}</span>
            </div>
            {entry.target ? <div className="break-all text-xs text-muted-foreground">{entry.target}</div> : null}
            {entry.detail ? <div className="break-all text-xs text-muted-foreground">{entry.detail}</div> : null}
            <div className="tabular break-all text-xs text-text-tertiary">
              {new Date(entry.atMs).toLocaleString()} · {entry.origin}
              {showIdentity ? ` · ${entry.identity}` : ''}
            </div>
          </div>
        ))
      ) : (
        <div className="w-full overflow-x-auto">
          <table className="w-full min-w-[720px] text-left text-xs">
            <thead className="border-b border-hairline text-caption text-text-tertiary">
              <tr>
                {COLUMNS.map((key) => (
                  <th key={key} className="px-2 py-1 font-medium">
                    {t(key)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody className="text-muted-foreground">
              {entries.map((entry) => (
                <tr key={entry.id} className="border-t border-hairline align-top first:border-t-0">
                  <td className="tabular whitespace-nowrap px-2 py-1">{new Date(entry.atMs).toLocaleString()}</td>
                  <td className="px-2 py-1">{entry.origin}</td>
                  <td className="px-2 py-1">
                    <div className="text-sm text-foreground">{entry.action}</div>
                    {showIdentity ? <div className="break-all">{pluginDisplayName(plugins, entry.identity)}</div> : null}
                  </td>
                  <td className="break-all px-2 py-1">{entry.target}</td>
                  <td className={cn('px-2 py-1', OUTCOME_CLASS[entry.outcome])}>{entry.outcome}</td>
                  <td className="break-all px-2 py-1">{entry.detail}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {nextBeforeId !== undefined ? (
        <div className="flex justify-center">
          <Button variant="outline" loading={loading} onClick={() => void load(nextBeforeId)}>
            {t('pluginAuditLoadMore')}
          </Button>
        </div>
      ) : null}
    </div>
  )
}
