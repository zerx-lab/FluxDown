/**
 * 「我的分享」数据源：经 background → 本机桌面端 → FluxCloud 读取分享列表。
 * 列表同时是分享入口的可用性探针（桌面端是否可达 / 是否支持分享 / 是否已登录 FluxCloud）。
 * 重取带序号，乱序返回的旧结果被丢弃。
 */
import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import type { SniffShareDto, SniffShareFailure, SniffShareReply } from "@/background/protocol";
import { sendAction } from "@/utils/messaging";
import { logError } from "@/utils/error-log";

export type SharesState =
  | { kind: "loading" }
  | { kind: "ready"; signedIn: boolean; shares: SniffShareDto[] }
  | { kind: "blocked"; failure: SniffShareFailure };

export interface MySharesApi {
  state: SharesState;
  /** 正在重取（旧数据仍保留在 `state`）。 */
  refreshing: boolean;
  reload: () => void;
  withdraw: (id: string) => Promise<SniffShareReply<{ share: SniffShareDto }>>;
}

/** background 不可达（扩展重启中等）时的失败应答，与 background 自己的失败同形。 */
function transportFailure(e: unknown): SniffShareFailure {
  logError("[FluxDown Options] sniff share request failed:", e);
  return { ok: false, code: "host_error", message: e instanceof Error ? e.message : String(e), issues: [] };
}

export function useMyShares(): MySharesApi {
  const [state, setState] = useState<SharesState>({ kind: "loading" });
  const [refreshing, setRefreshing] = useState(false);
  const seq = useRef(0);

  const reload = useCallback(() => {
    const id = ++seq.current;
    setRefreshing(true);
    sendAction<"sniffRuleShares">({ action: "sniffRuleShares" })
      .catch(transportFailure)
      .then((reply) => {
        if (id !== seq.current) return;
        setState(reply.ok ? { kind: "ready", signedIn: reply.data.signedIn, shares: reply.data.shares } : { kind: "blocked", failure: reply });
        setRefreshing(false);
      });
  }, []);

  useEffect(reload, [reload]);

  const withdraw = useCallback(
    (id: string) =>
      sendAction<"sniffRuleWithdraw">({ action: "sniffRuleWithdraw", id }).catch(transportFailure),
    [],
  );

  return { state, refreshing, reload, withdraw };
}
