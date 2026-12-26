// 规则列表的读写：每次改动都在主机最新的列表上重算，别处同时改过的规则不会被旧副本覆盖。
import { computed, effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import {
  type ConfigListDeps,
  createConfigListPatcher,
  encodeProxyRules,
  parseProxyRules,
  PROXY_RULES_KEY,
  type ProxyRule,
} from "../../../shared/settings";
import { type PageHost, reasonOf, usePageHost } from "../../../shell";
import { useSaver } from "./saver";

const proxyRulesWriter = (deps: ConfigListDeps) =>
  createConfigListPatcher<ProxyRule>(deps, PROXY_RULES_KEY, parseProxyRules, encodeProxyRules, "proxy.rules");

/** 改动代理规则；`mutate` 返回 null 表示要改的规则已在别处变了，此时不写入并返回 false。 */
export async function editProxyRules(
  { settings }: PageHost,
  mutate: (list: ProxyRule[]) => ProxyRule[] | null,
): Promise<boolean> {
  let applied = true;
  await settings.writer(proxyRulesWriter)((list) => {
    const next = mutate(list);
    applied = next !== null;
    return next;
  });
  return applied;
}

/**
 * 把一项放到新顺序里它前一项的后面。只移动这一项，别处新增或调整的其他项保持原样；
 * 这一项或前一项已经不在时返回 null。
 */
export function placed<T>(list: readonly T[], keyOf: (item: T) => string, order: readonly T[], to: number): T[] | null {
  const target = order[to];
  if (target === undefined) return null;
  const item = list.find((each) => keyOf(each) === keyOf(target));
  if (item === undefined) return null;
  const rest = list.filter((each) => each !== item);
  const before = order[to - 1];
  if (before === undefined) return [item, ...rest];
  const at = rest.findIndex((each) => keyOf(each) === keyOf(before));
  return at < 0 ? null : [...rest.slice(0, at + 1), item, ...rest.slice(at + 1)];
}

export interface EditableList<T> {
  items: () => readonly T[];
  /** 最近一次没有保存成功的原因。 */
  error: () => string | null;
  /** 先显示 `next` 再写入；`write` 返回 false 或失败时恢复主机上的内容。 */
  apply: (next: readonly T[], write: () => Promise<boolean>) => Promise<void>;
}

/** `title` 是这份列表的名称，离开后才知道没有保存成功时用在提示条里。 */
export function useEditableList<T>(title: () => string, read: () => readonly T[]): EditableList<T> {
  const host = usePageHost();
  const saver = useSaver();
  const stored = computed(read);
  const pending = signal<readonly T[] | null>(null);
  const error = signal<string | null>(null);
  // 主机推来新内容后以它为准。
  effect(() => {
    stored();
    untracked(() => pending.set(null));
  });
  const fail = (reason: string) => {
    error.set(reason);
    pending.set(null);
    saver.tellIfGone(untracked(title), reason);
  };
  return {
    items: () => pending() ?? stored(),
    error,
    apply: async (next, write) => {
      pending.set(next);
      error.set(null);
      try {
        if (!(await write())) fail(t("localServiceConflict"));
      } catch (reason) {
        fail(reasonOf(reason, host.name()));
      }
    },
  };
}
