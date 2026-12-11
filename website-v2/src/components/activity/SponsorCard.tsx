/**
 * 嵌入式赞助卡片（参考 super.engineering/sponsor 极简双栏设计）：
 * - 左栏：柔和珠光立体爱心 + 随金额档位变化的暖心反馈语
 * - 右栏：- / 金额 / + 步进器 + 4 档快捷金额 + 微信支付 / 加密货币切换 + 一键赞助主按钮
 * - 不展示历史赞助总额或赞助墙；微信支付复用站点 `/api/pay/create` + `/api/pay/status` 扫码流程
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowUpRight, CircleCheck, LoaderCircle, Minus, Plus, RefreshCw } from "lucide-react";
import type { Lang } from "@/i18n/config";
import { activity } from "@/i18n/messages/activity";
import { sponsor } from "@/i18n/messages/sponsor";
import { href } from "@/i18n/routing";
import { withBase } from "@/lib/base";
import Dialog from "@/components/pay/Dialog";
import { QrTile, WechatBadge } from "@/components/pay/WechatQr";
import Heart3D from "./Heart3D";

const PRESETS = [10, 20, 50, 100] as const;
const POLL_INTERVAL = 2500;
const POLL_TIMEOUT = 5 * 60 * 1000;

type PayMethod = "wechat" | "crypto";
type PayState =
  | { phase: "idle" }
  | { phase: "creating" }
  | { phase: "pending"; codeUrl: string; outTradeNo: string }
  | { phase: "paid" }
  | { phase: "error"; message: string };

function stepAmount(current: number, dir: -1 | 1): number {
  const step = current >= 100 || (dir === 1 && current >= 50) ? 10 : 5;
  return Math.max(1, Math.min(9999, current + dir * step));
}

function moodIndex(amount: number): 0 | 1 | 2 | 3 {
  if (amount >= 100) return 3;
  if (amount >= 50) return 2;
  if (amount >= 20) return 1;
  return 0;
}

export default function SponsorCard({ lang }: { lang: Lang }) {
  const t = activity[lang].sponsor;
  const st = sponsor[lang];
  const [amount, setAmount] = useState<number>(20);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("20");
  const [method, setMethod] = useState<PayMethod>("wechat");
  const [pay, setPay] = useState<PayState>({ phase: "idle" });

  const pollTimer = useRef<number | null>(null);
  const pollDeadline = useRef(0);

  const stopPolling = useCallback(() => {
    if (pollTimer.current !== null) {
      window.clearTimeout(pollTimer.current);
      pollTimer.current = null;
    }
  }, []);

  useEffect(() => stopPolling, [stopPolling]);

  const poll = useCallback(
    (outTradeNo: string) => {
      const tick = async () => {
        if (Date.now() > pollDeadline.current) {
          stopPolling();
          setPay({ phase: "error", message: st.pay.timeout });
          return;
        }
        try {
          const res = await fetch(withBase(`/api/pay/status?outTradeNo=${encodeURIComponent(outTradeNo)}`));
          if (res.ok) {
            const data = (await res.json()) as { paid?: boolean };
            if (data.paid) {
              stopPolling();
              setPay({ phase: "paid" });
              return;
            }
          }
        } catch {
          // keep polling
        }
        pollTimer.current = window.setTimeout(tick, POLL_INTERVAL);
      };
      pollTimer.current = window.setTimeout(tick, POLL_INTERVAL);
    },
    [stopPolling, st.pay.timeout],
  );

  async function startWechatPay() {
    if (amount < 1) return;
    stopPolling();
    setPay({ phase: "creating" });
    try {
      const res = await fetch(withBase("/api/pay/create"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ amountCents: Math.round(amount * 100), subject: "Support FluxDown" }),
      });
      if (!res.ok) {
        const data = (await res.json().catch(() => ({}))) as { error?: string };
        setPay({
          phase: "error",
          message: res.status === 503 ? st.pay.unavailable : data.error || st.pay.failed,
        });
        return;
      }
      const data = (await res.json()) as { codeUrl?: string; outTradeNo?: string };
      if (!data.codeUrl || !data.outTradeNo) {
        setPay({ phase: "error", message: st.pay.failed });
        return;
      }
      pollDeadline.current = Date.now() + POLL_TIMEOUT;
      setPay({ phase: "pending", codeUrl: data.codeUrl, outTradeNo: data.outTradeNo });
      poll(data.outTradeNo);
    } catch {
      setPay({ phase: "error", message: st.pay.failed });
    }
  }

  const closeDialog = () => {
    stopPolling();
    setPay({ phase: "idle" });
  };

  const commitDraft = () => {
    setEditing(false);
    const parsed = Math.round(Number(draft));
    if (Number.isFinite(parsed) && parsed >= 1) {
      setAmount(Math.min(9999, parsed));
    } else {
      setDraft(String(amount));
    }
  };

  const level = moodIndex(amount);
  const moodLine = t.moods[level];
  const sponsorPageUrl = href("/sponsor", lang);

  return (
    <>
      <div className="wb-sponsor-card">
        {/* 左栏：心形主视觉 + 动态暖心文案 */}
        <div className="wb-sponsor-visual">
          <Heart3D amount={amount} level={level} />
          <p className="wb-sponsor-mood">{moodLine}</p>
        </div>

        {/* 右栏：金额步进器 + 快捷档位 + 支付方式 + 赞助按钮 */}
        <div className="wb-sponsor-controls">
          <div className="wb-amount-row">
            <button
              type="button"
              className="wb-step-btn"
              aria-label={t.decrease}
              disabled={amount <= 1}
              onClick={() => {
                const next = stepAmount(amount, -1);
                setAmount(next);
                setDraft(String(next));
              }}
            >
              <Minus size={15} aria-hidden />
            </button>

            <div className="wb-amount-display">
              <span className="wb-currency">¥</span>
              {editing ? (
                <input
                  type="number"
                  min={1}
                  max={9999}
                  autoFocus
                  value={draft}
                  aria-label={t.amountAria}
                  onChange={(e) => setDraft(e.target.value)}
                  onBlur={commitDraft}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") commitDraft();
                    if (e.key === "Escape") {
                      setDraft(String(amount));
                      setEditing(false);
                    }
                  }}
                  className="wb-amount-input font-mono tabular-nums"
                />
              ) : (
                <button
                  type="button"
                  className="wb-amount-val font-mono tabular-nums"
                  title={t.clickToEdit}
                  onClick={() => {
                    setDraft(String(amount));
                    setEditing(true);
                  }}
                >
                  {amount}
                </button>
              )}
            </div>

            <button
              type="button"
              className="wb-step-btn"
              aria-label={t.increase}
              onClick={() => {
                const next = stepAmount(amount, 1);
                setAmount(next);
                setDraft(String(next));
              }}
            >
              <Plus size={15} aria-hidden />
            </button>
          </div>

          <div className="wb-preset-row" role="group" aria-label={t.presetsAria}>
            {PRESETS.map((v) => (
              <button
                key={v}
                type="button"
                className="wb-preset-btn font-mono tabular-nums"
                data-active={amount === v ? "true" : undefined}
                onClick={() => {
                  setAmount(v);
                  setDraft(String(v));
                  setEditing(false);
                }}
              >
                ¥{v}
              </button>
            ))}
          </div>

          <div className="wb-method-switch" role="tablist" aria-label={st.methodsLabel}>
            <button
              type="button"
              role="tab"
              aria-selected={method === "wechat"}
              onClick={() => setMethod("wechat")}
            >
              {st.methods.wechat}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={method === "crypto"}
              onClick={() => setMethod("crypto")}
            >
              {st.methods.crypto}
            </button>
          </div>

          {method === "wechat" ? (
            <button
              type="button"
              className="wb-sponsor-cta"
              disabled={pay.phase === "creating"}
              onClick={() => void startWechatPay()}
            >
              <span>{t.ctaWechat(amount)}</span>
              <ArrowUpRight size={16} aria-hidden />
            </button>
          ) : (
            <a href={sponsorPageUrl} className="wb-sponsor-cta">
              <span>{t.ctaCrypto}</span>
              <ArrowUpRight size={16} aria-hidden />
            </a>
          )}

          <p className="wb-sponsor-footnote">
            {method === "wechat" ? t.footnoteWechat(amount) : t.footnoteCrypto}
          </p>
        </div>
      </div>

      {/* 微信扫码支付弹窗（复用全站支付 Dialog + QrTile） */}
      <Dialog
        open={pay.phase !== "idle"}
        onClose={closeDialog}
        title={st.pay.dialogTitle}
        closeLabel={st.pay.close}
      >
        {pay.phase === "creating" && (
          <div className="flex flex-col items-center gap-3 py-8 text-center">
            <LoaderCircle size={28} className="animate-spin text-accent-ink" aria-hidden />
            <p className="text-[14px] text-muted">{st.pay.waiting}</p>
          </div>
        )}

        {pay.phase === "pending" && (
          <div className="flex flex-col items-center gap-4 py-2 text-center">
            <WechatBadge label={st.methods.wechat} />
            <div className="font-mono text-[24px] font-semibold tabular-nums text-fg">¥{amount}</div>
            <QrTile value={pay.codeUrl} />
            <p className="text-[13px] text-muted">{st.pay.scanHint}</p>
            <p className="inline-flex items-center gap-1.5 text-[12px] text-subtle">
              <LoaderCircle size={13} className="animate-spin" aria-hidden />
              {st.pay.waiting}
            </p>
          </div>
        )}

        {pay.phase === "paid" && (
          <div className="flex flex-col items-center gap-3 py-6 text-center">
            <CircleCheck size={36} className="text-ok" aria-hidden />
            <p className="text-[17px] font-semibold text-fg">{st.pay.thanksTitle}</p>
            <p className="text-[13.5px] text-muted max-w-[30ch]">{st.pay.thanksBody}</p>
            <button type="button" className="btn btn-primary btn-sm mt-2" onClick={closeDialog}>
              {st.pay.close}
            </button>
          </div>
        )}

        {pay.phase === "error" && (
          <div className="flex flex-col items-center gap-3 py-6 text-center">
            <p className="text-[15px] font-semibold text-fg">{st.pay.errorTitle}</p>
            <p className="text-[13px] text-muted">{pay.message}</p>
            <button
              type="button"
              className="btn btn-secondary btn-sm mt-1"
              onClick={() => void startWechatPay()}
            >
              <RefreshCw size={13} aria-hidden />
              {st.pay.retry}
            </button>
          </div>
        )}
      </Dialog>
    </>
  );
}
