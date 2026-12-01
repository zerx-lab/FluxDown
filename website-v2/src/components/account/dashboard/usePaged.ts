import { useEffect, useRef, useState } from "react";
import type { AccountResult } from "@/lib/account/client";
import { REFERRAL_PAGE_SIZE, type ReferralPage } from "@/lib/account/types";
import type { Guard } from "./resource";

export interface Paged<T> {
  /** `loading` 时保留上一页的 `items`,列表不闪空。 */
  status: "loading" | "ready" | "error";
  total: number;
  items: T[];
  errorCode: string | null;
  page: number;
  /** 总页数(至少 1)。 */
  pages: number;
  setPage: (page: number) => void;
  reload: () => void;
}

interface State<T> {
  status: Paged<T>["status"];
  total: number;
  items: T[];
  errorCode: string | null;
}

/**
 * 推介分页列表:页码、`key`(过滤词 / 外部刷新序号)或 `reload()` 变化即重拉,过期响应丢弃。
 * 删除后当前页越过末页时退到最后一页。
 */
export function usePaged<T>(
  fetchPage: (page: number) => Promise<AccountResult<ReferralPage<T>>>,
  key: string,
  guard: Guard,
): Paged<T> {
  const [page, setPage] = useState(1);
  const [version, setVersion] = useState(0);
  const [state, setState] = useState<State<T>>({ status: "loading", total: 0, items: [], errorCode: null });
  const fetchRef = useRef(fetchPage);
  fetchRef.current = fetchPage;
  const guardRef = useRef(guard);
  guardRef.current = guard;

  useEffect(() => {
    let alive = true;
    setState((s) => ({ ...s, status: "loading", errorCode: null }));
    void fetchRef.current(page).then((res) => {
      if (!alive) return;
      if (!res.ok) {
        if (!guardRef.current(res)) setState((s) => ({ ...s, status: "error", errorCode: res.code }));
        return;
      }
      const { total, items } = res.data;
      const last = Math.max(1, Math.ceil(total / REFERRAL_PAGE_SIZE));
      if (items.length === 0 && page > last) {
        setPage(last);
        return;
      }
      setState({ status: "ready", total, items, errorCode: null });
    });
    return () => {
      alive = false;
    };
  }, [page, version, key]);

  return {
    ...state,
    page,
    pages: Math.max(1, Math.ceil(state.total / REFERRAL_PAGE_SIZE)),
    setPage,
    reload: () => setVersion((v) => v + 1),
  };
}
