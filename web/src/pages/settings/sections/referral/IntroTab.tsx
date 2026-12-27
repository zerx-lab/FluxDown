// 推介「说明」：统计卡 + 活动说明 + 规则卡 + 兑付联系方式。

import { useT } from '../../../../i18n'
import type { CloudReferralSummary } from '../../../../lib/rpc'
import { Card } from '../../../../ui'
import { Markdown } from '../../../assistant/MarkdownView'
import { SettingsCustomRow, SettingsSection } from '../../kit'
import { formatMinor } from '../account/billing'
import { Notice } from '../account/parts'

function StatCard({ label, value }: { label: string; value: string }) {
  return (
    <Card className="flex min-w-0 flex-col gap-1 p-3">
      <span className="text-xs text-muted-foreground">{label}</span>
      <span className="truncate text-xl font-semibold text-foreground tabular">{value}</span>
    </Card>
  )
}

export function IntroTab({ summary }: { summary: CloudReferralSummary }) {
  const t = useT()
  const description = summary.description.trim()
  const contact = summary.contact.trim()
  return (
    <div className="flex flex-col gap-4">
      {summary.enabled ? null : <Notice tone="warning">{t('accountReferralDisabledNotice')}</Notice>}
      <div className="grid grid-cols-3 gap-3 narrow:grid-cols-1">
        <StatCard label={t('accountReferralStatPending')} value={formatMinor(summary.pendingRewardMinor, 'CNY')} />
        <StatCard label={t('accountReferralStatPaid')} value={formatMinor(summary.paidRewardMinor, 'CNY')} />
        <StatCard label={t('accountReferralStatInvited')} value={String(summary.invitedCount)} />
      </div>
      {summary.rewardEnabled ? null : <Notice tone="info">{t('accountReferralRewardDisabledNotice')}</Notice>}
      {description ? (
        <Card className="min-w-0 p-3 select-text">
          <Markdown text={description} />
        </Card>
      ) : null}
      {summary.rules.length > 0 ? (
        <SettingsSection title={t('accountReferralRulesTitle')}>
          {summary.rules.map((rule) => (
            <SettingsCustomRow key={rule.planCode} className="py-2">
              <div className="text-sm break-words text-foreground">
                {t('accountReferralRuleItem', { planName: rule.planName, percent: rule.rewardPercent, discount: formatMinor(rule.discountMinor, 'CNY') })}
              </div>
            </SettingsCustomRow>
          ))}
        </SettingsSection>
      ) : null}
      {contact ? <div className="text-xs text-text-tertiary">{t('accountReferralRedeemHint', { contact })}</div> : null}
    </div>
  )
}
