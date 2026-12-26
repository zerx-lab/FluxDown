import { useCallback, useEffect, useRef, useState } from "react";
import type { Lang } from "@/i18n/config";
import { sponsor } from "@/i18n/messages/sponsor";
import { withBase } from "@/lib/base";

/** WeChat QR flow: POST /api/pay/create → show `codeUrl` → poll /api/pay/status until paid. */

const POLL_INTERVAL = 2500;
const POLL_TIMEOUT = 5 * 60 * 1000;

interface Order {
  codeUrl: string;
  outTradeNo: string;
}

export type PayState =
  | { phase: "idle" }
  | { phase: "creating" }
  | ({ phase: "pending" } & Order)
  | { phase: "paid" }
  | { phase: "error"; message: string };

export function useWechatPay(lang: Lang, onPaid?: (outTradeNo: string) => void) {
  const t = sponsor[lang].pay;
  const [pay, setPay] = useState<PayState>({ phase: "idle" });
  const run = useRef<AbortController | null>(null);
  /** Unpaid orders by amount: switching back to an amount shows the same code instead of opening a new order. */
  const orders = useRef(new Map<number, Order & { expires: number }>());
  // The poll outlives renders; always call the latest callback.
  const paid = useRef(onPaid);
  useEffect(() => {
    paid.current = onPaid;
  }, [onPaid]);

  useEffect(() => () => run.current?.abort(), []);

  const start = useCallback(
    async (yuan: number) => {
      run.current?.abort();
      const { signal } = (run.current = new AbortController());
      const amountCents = Math.round(yuan * 100);
      try {
        let order = orders.current.get(amountCents);
        if (!order || order.expires < Date.now()) {
          setPay({ phase: "creating" });
          const res = await fetch(withBase("/api/pay/create"), {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ amountCents, subject: "Support FluxDown" }),
          });
          const data = (await res.json().catch(() => ({}))) as { codeUrl?: string; outTradeNo?: string; error?: string };
          if (res.ok && data.codeUrl && data.outTradeNo) {
            order = { codeUrl: data.codeUrl, outTradeNo: data.outTradeNo, expires: Date.now() + POLL_TIMEOUT };
            orders.current.set(amountCents, order);
          } else {
            if (!signal.aborted) setPay({ phase: "error", message: res.status === 503 ? t.unavailable : data.error || t.failed });
            return;
          }
        }
        if (signal.aborted) return;
        const { codeUrl, outTradeNo } = order;
        setPay({ phase: "pending", codeUrl, outTradeNo });
        const deadline = Date.now() + POLL_TIMEOUT;
        while (Date.now() < deadline) {
          await new Promise((resolve) => window.setTimeout(resolve, POLL_INTERVAL));
          if (signal.aborted) return;
          // A dropped poll is not a failed payment: ask again next round.
          const status = await fetch(withBase(`/api/pay/status?outTradeNo=${encodeURIComponent(outTradeNo)}`), { signal })
            .then((res) => (res.ok ? (res.json() as Promise<{ paid?: boolean }>) : null))
            .catch(() => null);
          if (signal.aborted) return;
          if (status?.paid) {
            orders.current.delete(amountCents);
            paid.current?.(outTradeNo);
            setPay({ phase: "paid" });
            return;
          }
        }
        orders.current.delete(amountCents);
        setPay({ phase: "error", message: t.timeout });
      } catch (error) {
        if (signal.aborted) return;
        console.error("[pay] order failed", error);
        setPay({ phase: "error", message: t.failed });
      }
    },
    [t],
  );

  /** Stops polling but keeps showing the last state, e.g. while a dialog animates out. */
  const stop = useCallback(() => run.current?.abort(), []);
  const reset = useCallback(() => {
    run.current?.abort();
    setPay({ phase: "idle" });
  }, []);

  return { pay, start, stop, reset };
}
