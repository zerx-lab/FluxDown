// 推介有奖（GPUI 账户页的子页 `setSubReferral`）：说明 / 我的推荐码 / 收益记录三标签。
// 进入拉 `agent.referral.summary`；活动关闭时说明与推荐码页提示，收益记录仍可查看。

import { useCallback, useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { rpc, useConnection } from '../../../../lib/rpc'
import type { CloudReferralSummary } from '../../../../lib/rpc'
import { SegmentedTabs } from '../../../../ui'
import { accountErrorKey } from '../account/errorText'
import { CodesTab } from './CodesTab'
import { IntroTab } from './IntroTab'
import { LoadFailed, LoadingBlock } from './parts'
import { RecordsTab } from './RecordsTab'

type SummaryState = { status: 'loading' } | { status: 'error'; key: string } | { status: 'ready'; summary: CloudReferralSummary }

type ReferralTab = 'intro' | 'codes' | 'records'

export function ReferralPanel() {
  const t = useT()
  const disabled = useConnection().phase !== 'ready'
  const [tab, setTab] = useState<ReferralTab>('intro')
  const [state, setState] = useState<SummaryState>({ status: 'loading' })

  const [version, setVersion] = useState(0)
  const load = useCallback(() => setVersion((value) => value + 1), [])

  useEffect(() => {
    let alive = true
    setState({ status: 'loading' })
    rpc.agent.referral
      .summary()
      .then((summary) => {
        if (alive) setState({ status: 'ready', summary })
      })
      .catch((error: unknown) => {
        if (!alive) return
        console.warn('[referral] summary failed', error)
        setState({ status: 'error', key: accountErrorKey(error) })
      })
    return () => {
      alive = false
    }
  }, [version])

  const gated = (render: (summary: CloudReferralSummary) => ReactNode): ReactNode => {
    if (state.status === 'loading') return <LoadingBlock />
    if (state.status === 'error') return <LoadFailed message={`${t('accountReferralLoadFailed')}：${t(state.key)}`} onRetry={load} />
    return render(state.summary)
  }

  return (
    <div className="flex flex-col gap-4">
      <SegmentedTabs<ReferralTab>
        className="self-start"
        value={tab}
        onValueChange={setTab}
        items={[
          { value: 'intro', label: t('accountReferralTabIntro') },
          { value: 'codes', label: t('accountReferralTabCode') },
          { value: 'records', label: t('accountReferralTabRecords') },
        ]}
      />
      {tab === 'intro' ? gated((summary) => <IntroTab summary={summary} />) : null}
      {tab === 'codes' ? gated((summary) => <CodesTab summary={summary} disabled={disabled} />) : null}
      {tab === 'records' ? <RecordsTab /> : null}
    </div>
  )
}
