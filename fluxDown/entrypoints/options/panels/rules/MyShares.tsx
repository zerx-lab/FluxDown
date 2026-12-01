/** 「我的分享」：本账号在 FluxCloud 分享过的规则集（审核状态、说明、撤回）。数据来自 useMyShares。 */
import type { JSX } from "preact";
import { useState } from "preact/hooks";
import type { SniffShareDto } from "@/background/protocol";
import { Badge } from "@/ui/components/Badge";
import { Button } from "@/ui/components/Button";
import { EmptyState } from "@/ui/components/EmptyState";
import { IconButton } from "@/ui/components/IconButton";
import { showToast } from "@/ui/components/Toast";
import { useT } from "@/ui/i18n";
import { shareFailureText } from "../../lib/rule-share";
import { ConfirmModal } from "../../parts";
import { SHARE_STATUS_TONES, shareStatusLabels } from "./share-labels";
import type { MySharesApi } from "./useMyShares";

function formatTime(iso: string): string {
  const ms = Date.parse(iso);
  return Number.isNaN(ms) ? iso : new Date(ms).toLocaleString();
}

/** 待审核或已上架的分享可以撤回；被拒绝 / 下架 / 已撤回的没有可撤回的内容。 */
function canWithdraw(share: SniffShareDto): boolean {
  return share.displayStatus === "pending" || share.displayStatus === "active";
}

export function MyShares(props: { api: MySharesApi }): JSX.Element {
  const t = useT();
  const { state, refreshing } = props.api;
  const [confirming, setConfirming] = useState<SniffShareDto | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const labels = shareStatusLabels();

  const withdraw = async (share: SniffShareDto) => {
    setConfirming(null);
    setBusyId(share.id);
    const reply = await props.api.withdraw(share.id);
    setBusyId(null);
    if (reply.ok) {
      showToast(t("rules.share.withdrawn", { title: share.title }), "success");
      props.api.reload();
    } else {
      showToast(shareFailureText(t, reply), "error");
    }
  };

  let body: JSX.Element;
  if (state.kind === "loading") {
    body = <p class="opt-row-desc">{t("rules.share.loading")}</p>;
  } else if (state.kind === "blocked") {
    body = (
      <div class="opt-warn" role="status">
        {shareFailureText(t, state.failure)}
      </div>
    );
  } else if (!state.signedIn) {
    body = (
      <div class="opt-warn" role="status">
        {t("rules.share.signInHint")}
      </div>
    );
  } else if (state.shares.length === 0) {
    body = <EmptyState icon="upload" title={t("rules.share.empty")} hint={t("rules.share.emptyHint")} />;
  } else {
    body = (
      <div class="opt-table-wrap">
        <table class="opt-table">
          <thead>
            <tr>
              <th>{t("rules.share.colTitle")}</th>
              <th>{t("rules.share.colStatus")}</th>
              <th>{t("rules.share.colRules")}</th>
              <th class="opt-col-nowrap">{t("rules.share.colUpdated")}</th>
              <th class="opt-col-actions" />
            </tr>
          </thead>
          <tbody>
            {state.shares.map((share) => {
              const note =
                share.displayStatus === "delisted" && share.delistReason
                  ? t("rules.share.delistReason", { reason: share.delistReason })
                  : share.latest.reviewNote
                    ? t("rules.share.reviewNote", { note: share.latest.reviewNote })
                    : "";
              return (
                <tr key={share.id}>
                  <td>
                    <div class="opt-rule-title">{share.title}</div>
                    {share.sites.length > 0 ? <div class="opt-rule-id">{share.sites.join(", ")}</div> : null}
                  </td>
                  <td>
                    <div class="opt-status-cell">
                      <Badge tone={SHARE_STATUS_TONES[share.displayStatus]}>{labels[share.displayStatus]}</Badge>
                    </div>
                    {note ? <div class="opt-reason-line">{note}</div> : null}
                  </td>
                  <td class="opt-cell-mono opt-cell-wrap">
                    {share.ruleIds.map((id) => (
                      <div key={id}>{id}</div>
                    ))}
                  </td>
                  <td class="opt-col-nowrap">{formatTime(share.updatedAt)}</td>
                  <td class="opt-col-actions">
                    {canWithdraw(share) ? (
                      <IconButton
                        icon="trash"
                        label={t("rules.share.withdraw")}
                        disabled={busyId === share.id}
                        onClick={() => setConfirming(share)}
                      />
                    ) : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    );
  }

  return (
    <div class="opt-card">
      <div class="opt-card-head">
        <h2 class="opt-card-title">{t("rules.share.mine")}</h2>
        <div class="opt-filters">
          <Button size="sm" disabled={refreshing} onClick={props.api.reload}>
            {t("rules.share.refresh")}
          </Button>
        </div>
      </div>
      <p class="opt-row-desc">{t("rules.share.mineDesc")}</p>
      {body}
      {confirming ? (
        <ConfirmModal
          title={t("rules.share.withdraw")}
          message={t("rules.share.withdrawConfirm", { title: confirming.title })}
          confirmLabel={t("rules.share.withdraw")}
          danger
          onCancel={() => setConfirming(null)}
          onConfirm={() => void withdraw(confirming)}
        />
      ) : null}
    </div>
  );
}
