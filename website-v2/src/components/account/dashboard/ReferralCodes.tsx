import { useEffect, useState } from "react";
import { Copy, Link2, Plus, Ticket, Trash2 } from "lucide-react";
import Dialog from "@/components/pay/Dialog";
import { formatMinor } from "@/components/pay/money";
import { isValidReferralCode, normalizeCode } from "@/components/pricing/referralLink";
import { withBase } from "@/lib/base";
import { accountApi, accountErrorText } from "@/lib/account/client";
import { MAX_REFERRAL_CODES, type ReferralCode, type ReferralPage } from "@/lib/account/types";
import type { DashboardCtx } from "./context";
import { formatDay } from "./format";
import { CopyButton, Pager } from "./ReferralParts";
import { EmptyState, ErrorLine, LoadFailed, Panel, Skeleton, Spinner, SubHead, TextField } from "./ui";
import { usePaged } from "./usePaged";

/** 推广链接:无语言前缀的定价页(按访客语言自动跳转,跳转保留查询串),`?ref=` 由定价页预填进购买对话框。 */
function inviteLink(code: string): string {
  return `${location.origin}${withBase("/pricing/")}?ref=${encodeURIComponent(code)}`;
}

function CodeRow({ item, ctx, onRemove }: { item: ReferralCode; ctx: DashboardCtx; onRemove: (item: ReferralCode) => void }) {
  const { t, lang } = ctx;
  const r = t.referral;
  const c = r.codes;
  const link = inviteLink(item.code);
  return (
    <li className="flex flex-col gap-4 px-4 py-4 sm:flex-row sm:items-start sm:justify-between sm:px-5">
      <div className="min-w-0 flex-1">
        <p className="num select-all break-all font-mono text-lg font-semibold tracking-[0.08em]">{item.code}</p>
        <p className="mt-1.5 flex flex-wrap gap-x-3 gap-y-0.5 text-[12.5px] text-muted">
          <span>{c.stats(item.paidOrderCount, formatMinor(item.rewardMinor, "CNY", lang))}</span>
          <time dateTime={item.createdAt}>{c.created(formatDay(item.createdAt, lang))}</time>
        </p>
        <p className="mt-1.5 select-all break-all font-mono text-[11.5px] text-subtle">{link}</p>
      </div>
      <div className="flex shrink-0 flex-wrap gap-2">
        <CopyButton value={item.code} label={c.copyCode} context={item.code} icon={Copy} copiedLabel={r.copied} failedLabel={r.copyFailed} />
        <CopyButton value={link} label={c.copyLink} context={item.code} icon={Link2} copiedLabel={r.copied} failedLabel={r.copyFailed} />
        <button type="button" onClick={() => onRemove(item)} className="btn btn-secondary btn-sm text-danger">
          <Trash2 size={13} aria-hidden />
          {c.remove}
          <span className="sr-only"> {item.code}</span>
        </button>
      </div>
    </li>
  );
}

function RowSkeleton() {
  return (
    <li className="space-y-2.5 px-4 py-4 sm:px-5">
      <Skeleton className="h-6 w-32" />
      <Skeleton className="h-3.5 w-56 max-w-full" />
    </li>
  );
}

function CreateDialog({ open, ctx, onClose, onCreated }: { open: boolean; ctx: DashboardCtx; onClose: () => void; onCreated: () => void }) {
  const { t, lang, guard } = ctx;
  const c = t.referral.codes;
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setDraft("");
    setError(null);
  }, [open]);

  const code = normalizeCode(draft);
  const invalid = code !== "" && !isValidReferralCode(code);

  async function submit() {
    if (busy || invalid) return;
    setBusy(true);
    setError(null);
    const res = await accountApi<ReferralCode>("referral/codes", { method: "POST", body: code === "" ? {} : { code } });
    setBusy(false);
    if (!res.ok) {
      if (!guard(res)) setError(accountErrorText(lang, res.code));
      return;
    }
    onCreated();
    onClose();
  }

  return (
    <Dialog open={open} onClose={onClose} title={c.createTitle} closeLabel={c.close} dismissible={!busy}>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <TextField
          id="referral-code-new"
          label={c.createLabel}
          hint={c.createHint}
          error={invalid ? c.createInvalid : error}
          value={draft}
          onChange={(e) => {
            setDraft(e.target.value.toUpperCase());
            setError(null);
          }}
          placeholder={c.createPlaceholder}
          maxLength={16}
          autoComplete="off"
          autoCapitalize="characters"
          autoFocus
          spellCheck={false}
          disabled={busy}
        />
        <div className="mt-6 grid grid-cols-2 gap-3">
          <button type="button" onClick={onClose} disabled={busy} className="btn btn-secondary disabled:opacity-60">
            {c.cancel}
          </button>
          <button type="submit" disabled={busy || invalid} className="btn btn-primary disabled:opacity-60">
            {busy && <Spinner />}
            {c.createSubmit}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

function RemoveDialog({ item, ctx, onClose, onRemoved }: { item: ReferralCode | null; ctx: DashboardCtx; onClose: () => void; onRemoved: () => void }) {
  const { t, lang, guard } = ctx;
  const c = t.referral.codes;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setError(null);
  }, [item]);

  async function confirm() {
    if (!item || busy) return;
    setBusy(true);
    setError(null);
    const res = await accountApi(`referral/codes/${encodeURIComponent(item.id)}`, { method: "DELETE" });
    setBusy(false);
    if (!res.ok) {
      if (!guard(res)) setError(accountErrorText(lang, res.code));
      return;
    }
    onRemoved();
    onClose();
  }

  return (
    <Dialog open={item != null} onClose={onClose} title={c.removeTitle} closeLabel={c.close} dismissible={!busy}>
      <p className="break-all rounded-lg bg-inset px-3 py-2 font-mono text-sm font-semibold tracking-[0.08em]">{item?.code}</p>
      <p className="mt-3 text-[13px] leading-relaxed text-muted">{c.removeDesc}</p>
      <ErrorLine text={error} />
      <div className="mt-6 grid grid-cols-2 gap-3">
        <button type="button" onClick={onClose} disabled={busy} className="btn btn-secondary disabled:opacity-60">
          {c.cancel}
        </button>
        <button
          type="button"
          onClick={() => void confirm()}
          disabled={busy}
          className="btn btn-primary bg-danger shadow-none hover:bg-danger disabled:opacity-60"
        >
          {busy && <Spinner />}
          {c.removeConfirm}
        </button>
      </div>
    </Dialog>
  );
}

/** 我的推荐码:分页列表(复制码 / 复制推广链接 / 删除)+ 新建;活动关闭或已达上限时不可新建。 */
export default function ReferralCodes({ ctx, enabled, refreshKey }: { ctx: DashboardCtx; enabled: boolean; refreshKey: number }) {
  const { t, guard } = ctx;
  const r = t.referral;
  const c = r.codes;
  const list = usePaged<ReferralCode>(
    (page) => accountApi<ReferralPage<ReferralCode>>(`referral/codes?page=${page}`),
    String(refreshKey),
    guard,
  );
  const [creating, setCreating] = useState(false);
  const [removing, setRemoving] = useState<ReferralCode | null>(null);
  const loaded = list.status === "ready";
  const full = list.total >= MAX_REFERRAL_CODES;

  return (
    <div className="space-y-5">
      <SubHead
        title={c.heading}
        lede={c.lede}
        actions={
          <div className="flex items-center gap-3">
            {loaded && <span className="num font-mono text-[12.5px] text-muted">{c.count(list.total, MAX_REFERRAL_CODES)}</span>}
            <button
              type="button"
              onClick={() => setCreating(true)}
              disabled={!enabled || !loaded || full}
              className="btn btn-primary btn-sm disabled:opacity-60"
            >
              <Plus size={14} aria-hidden />
              {c.create}
            </button>
          </div>
        }
      />
      {enabled && loaded && full && <p className="text-[12.5px] leading-relaxed text-muted">{c.limit(MAX_REFERRAL_CODES)}</p>}

      {list.status === "error" ? (
        <LoadFailed text={c.loadFailed} retryLabel={t.common.retry} onRetry={list.reload} />
      ) : list.items.length === 0 && !loaded ? (
        <Panel>
          <ul className="divide-y divide-line" role="status" aria-busy="true" aria-label={t.common.loading}>
            <RowSkeleton />
            <RowSkeleton />
          </ul>
        </Panel>
      ) : list.items.length === 0 ? (
        <Panel>
          <EmptyState icon={Ticket} title={c.empty} desc={enabled ? c.emptyDesc : undefined} />
        </Panel>
      ) : (
        <Panel>
          <ul className="divide-y divide-line" aria-busy={!loaded}>
            {list.items.map((item) => (
              <CodeRow key={item.id} item={item} ctx={ctx} onRemove={setRemoving} />
            ))}
          </ul>
        </Panel>
      )}
      <Pager page={list.page} pages={list.pages} busy={!loaded} onPage={list.setPage} labels={r.pager} />

      <CreateDialog open={creating} ctx={ctx} onClose={() => setCreating(false)} onCreated={list.reload} />
      <RemoveDialog item={removing} ctx={ctx} onClose={() => setRemoving(null)} onRemoved={list.reload} />
    </div>
  );
}
