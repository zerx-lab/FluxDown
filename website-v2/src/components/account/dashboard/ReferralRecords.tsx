import { useEffect, useState } from "react";
import { Gift, Search } from "lucide-react";
import { formatMinor } from "@/components/pay/money";
import { accountApi } from "@/lib/account/client";
import type { ReferralPage, ReferralRecord } from "@/lib/account/types";
import type { DashboardCtx } from "./context";
import { formatDateTime, formatDay, lookup } from "./format";
import { Pager } from "./ReferralParts";
import { Clip, EmptyState, LoadFailed, Panel, Skeleton, SubHead } from "./ui";
import { usePaged } from "./usePaged";

const SEARCH_DEBOUNCE_MS = 300;

const STATUS_TONE: Record<string, string> = {
  pending: "text-warn",
  paid: "text-ok",
  revoked: "text-subtle",
};

function RecordRow({ item, ctx }: { item: ReferralRecord; ctx: DashboardCtx }) {
  const { t, lang } = ctx;
  const rec = t.referral.records;
  return (
    <li className="px-4 py-4 sm:px-5">
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <p className="text-sm font-semibold">
            <Clip text={item.buyerLabel} />
          </p>
          <p className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-[12.5px] text-muted">
            <time dateTime={item.createdAt}>{formatDateTime(item.createdAt, lang)}</time>
            {item.referralCode && <span className="num font-mono">{item.referralCode}</span>}
            <span className="num">
              {rec.orderAmount(formatMinor(item.orderAmountMinor, "CNY", lang))} · {item.rewardPercent}%
            </span>
          </p>
        </div>
        <div className="shrink-0 text-right">
          <p className="num font-mono text-sm font-semibold text-accent-ink">+{formatMinor(item.rewardMinor, "CNY", lang)}</p>
          <span className={`chip mt-1.5 ${STATUS_TONE[item.status] ?? ""}`}>{lookup(rec.statuses, item.status)}</span>
        </div>
      </div>
      {item.status === "paid" && item.paidAt && (
        <p className="mt-2 text-[12.5px] text-subtle">
          <time dateTime={item.paidAt}>{rec.paidAt(formatDay(item.paidAt, lang))}</time>
        </p>
      )}
    </li>
  );
}

function RowSkeleton() {
  return (
    <li className="flex justify-between gap-4 px-4 py-4 sm:px-5">
      <div className="space-y-2">
        <Skeleton className="h-4 w-28" />
        <Skeleton className="h-3.5 w-52 max-w-full" />
      </div>
      <div className="space-y-2">
        <Skeleton className="ml-auto h-4 w-14" />
        <Skeleton className="ml-auto h-6 w-14 rounded-full" />
      </div>
    </li>
  );
}

/** 收益记录:买家搜索(300ms 防抖,回到第 1 页)+ 分页列表;买家标签由 FluxCloud 脱敏。 */
export default function ReferralRecords({ ctx, refreshKey }: { ctx: DashboardCtx; refreshKey: number }) {
  const { t, guard } = ctx;
  const r = t.referral;
  const rec = r.records;
  const [query, setQuery] = useState("");
  const [term, setTerm] = useState("");
  const list = usePaged<ReferralRecord>(
    (page) => {
      const params = new URLSearchParams({ page: String(page) });
      if (term) params.set("q", term);
      return accountApi<ReferralPage<ReferralRecord>>(`referral/records?${params}`);
    },
    `${refreshKey}:${term}`,
    guard,
  );
  const { setPage } = list;
  const loaded = list.status === "ready";

  useEffect(() => {
    const id = window.setTimeout(() => {
      const next = query.trim();
      if (next === term) return;
      setTerm(next);
      setPage(1);
    }, SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(id);
  }, [query, term, setPage]);

  return (
    <div className="space-y-5">
      <SubHead title={rec.heading} lede={rec.lede} />
      <div className="relative">
        <Search size={15} aria-hidden className="pointer-events-none absolute inset-y-0 left-3.5 my-auto text-subtle" />
        <input
          type="search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder={rec.search}
          aria-label={rec.search}
          maxLength={254}
          autoComplete="off"
          spellCheck={false}
          className="field pl-10"
        />
      </div>

      {list.status === "error" ? (
        <LoadFailed text={rec.loadFailed} retryLabel={t.common.retry} onRetry={list.reload} />
      ) : list.items.length === 0 && !loaded ? (
        <Panel>
          <ul className="divide-y divide-line" role="status" aria-busy="true" aria-label={t.common.loading}>
            <RowSkeleton />
            <RowSkeleton />
          </ul>
        </Panel>
      ) : list.items.length === 0 ? (
        <Panel>
          {term ? (
            <EmptyState icon={Search} title={rec.searchEmpty} />
          ) : (
            <EmptyState icon={Gift} title={rec.empty} desc={rec.emptyDesc} />
          )}
        </Panel>
      ) : (
        <Panel>
          <ul className="divide-y divide-line" aria-busy={!loaded}>
            {list.items.map((item) => (
              <RecordRow key={item.id} item={item} ctx={ctx} />
            ))}
          </ul>
        </Panel>
      )}
      <Pager page={list.page} pages={list.pages} busy={!loaded} onPage={setPage} labels={r.pager} />
    </div>
  );
}
