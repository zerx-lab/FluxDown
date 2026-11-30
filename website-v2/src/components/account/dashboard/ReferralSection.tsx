import { useEffect, useState } from "react";
import { ChevronRight } from "lucide-react";
import Markdown from "@/components/assistant/Markdown";
import { formatMinor } from "@/components/pay/money";
import type { ReferralSummary } from "@/lib/account/types";
import type { DashboardCtx } from "./context";
import ReferralCodes from "./ReferralCodes";
import { Notice } from "./ReferralParts";
import ReferralRecords from "./ReferralRecords";
import { ErrorLine, LoadFailed, Panel, RefreshButton, SectionHead, Skeleton, SubHead } from "./ui";

function Stat({ label, value }: { label: string; value: string }) {
  return (
    <div className="cell">
      <p className="font-mono text-[11.5px] uppercase tracking-[0.14em] text-muted">{label}</p>
      <p className="num mt-4 min-w-0 truncate text-3xl font-semibold leading-tight tracking-tight" title={value}>
        {value}
      </p>
    </div>
  );
}

function SummarySkeleton({ label }: { label: string }) {
  return (
    <div role="status" aria-busy="true" aria-label={label} className="cells border border-line sm:grid-cols-3">
      {[0, 1, 2].map((i) => (
        <div key={i} className="cell space-y-4">
          <Skeleton className="h-3 w-24" />
          <Skeleton className="h-8 w-20" />
        </div>
      ))}
    </div>
  );
}

/** 活动提示与累计统计:分区顶部一眼可见的数字。 */
function Stats({ summary, ctx }: { summary: ReferralSummary; ctx: DashboardCtx }) {
  const r = ctx.t.referral;
  return (
    <div className="space-y-5">
      {!summary.enabled && <Notice>{r.disabled}</Notice>}
      {!summary.rewardEnabled && <Notice>{r.rewardDisabled}</Notice>}
      <div className="cells border border-line sm:grid-cols-3">
        <Stat label={r.stats.pending} value={formatMinor(summary.pendingRewardMinor, "CNY", ctx.lang)} />
        <Stat label={r.stats.paid} value={formatMinor(summary.paidRewardMinor, "CNY", ctx.lang)} />
        <Stat label={r.stats.invited} value={String(summary.invitedCount)} />
      </div>
    </div>
  );
}

/**
 * 规则(放在分区末尾):各套餐立减 / 返利与兑付联系方式常显;后台维护的长篇说明按 Markdown 渲染,默认折叠。
 * 说明只经 React 元素输出,不注入 HTML。
 */
function Rules({ summary, ctx }: { summary: ReferralSummary; ctx: DashboardCtx }) {
  const { t, lang } = ctx;
  const r = t.referral;
  const description = summary.description.trim();
  const contact = summary.contact.trim();
  if (description === "" && summary.rules.length === 0 && contact === "") return null;

  return (
    <div className="space-y-5">
      <SubHead title={r.rules.heading} />
      <Panel className="space-y-4 p-4 sm:p-5">
        {summary.rules.length > 0 && (
          <ul className="list-disc space-y-1.5 pl-5 text-[13px] leading-relaxed text-muted">
            {summary.rules.map((rule) => (
              <li key={rule.planCode} className="break-words">
                {r.rules.item(
                  rule.planName || rule.planCode,
                  rule.rewardPercent,
                  rule.discountMinor > 0 ? formatMinor(rule.discountMinor, "CNY", lang) : "",
                )}
              </li>
            ))}
          </ul>
        )}
        {contact && <p className="break-words text-[12.5px] leading-relaxed text-muted">{r.redeem(contact)}</p>}
        {description && (
          <details className="group border-t border-line pt-4">
            <summary className="flex cursor-pointer list-none items-center gap-1.5 text-[13px] font-medium text-accent-ink [&::-webkit-details-marker]:hidden">
              <ChevronRight size={14} aria-hidden className="transition-transform group-open:rotate-90 motion-reduce:transition-none" />
              {r.rules.details}
            </summary>
            <div className="mt-4 break-words">
              <Markdown text={description} labels={{ copy: r.copy, copied: r.copied }} />
            </div>
          </details>
        )}
      </Panel>
    </div>
  );
}

/** 推介有奖:本人推介概况 + 推荐码管理 + 收益记录(FluxCloud `/api/v1/referral/*`,经账户 BFF)。 */
export default function ReferralSection({ ctx }: { ctx: DashboardCtx }) {
  const { t, referral } = ctx;
  const r = t.referral;
  // 刷新按钮同时重拉两个分页列表(列表的页码与搜索词保留)。
  const [refreshKey, setRefreshKey] = useState(0);

  useEffect(() => {
    referral.load();
  }, [referral.load]);

  const summary = referral.data;
  const refresh = () => {
    referral.reload();
    setRefreshKey((k) => k + 1);
  };

  return (
    <section aria-labelledby="section-heading">
      <SectionHead
        title={r.title}
        lede={r.lede}
        actions={
          <RefreshButton label={t.common.refresh} busy={referral.status === "loading" || referral.refreshing} onClick={refresh} />
        }
      />
      <div className="mt-8 space-y-10">
        <div>
          {referral.status === "error" && summary == null ? (
            <LoadFailed text={r.loadFailed} retryLabel={t.common.retry} onRetry={referral.reload} />
          ) : summary == null ? (
            <SummarySkeleton label={t.common.loading} />
          ) : (
            <Stats summary={summary} ctx={ctx} />
          )}
          {referral.errorCode && summary != null && <ErrorLine text={r.loadFailed} />}
        </div>
        <ReferralCodes ctx={ctx} enabled={summary?.enabled === true} refreshKey={refreshKey} />
        <ReferralRecords ctx={ctx} refreshKey={refreshKey} />
        {summary != null && <Rules summary={summary} ctx={ctx} />}
      </div>
    </section>
  );
}
