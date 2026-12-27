// 清除浏览数据：用户立即清除，或按「退出时清除」自动清除。书签始终保留。
import { untracked } from "nsh";
import { bridge, BridgeError, native } from "../../../bridge";
import { prefs } from "../../../store";
import { logFailure } from "../../../store/log";
import { clearVisits, loadVisits } from "./history";

export const CLEAR_ON_EXIT = "ui.browser.clear_on_exit";

export const clearsOnExit = (): boolean => prefs.get(CLEAR_ON_EXIT, false);

export interface ClearChoice {
  history: boolean;
  /** Cookie 与网站数据，登录状态也在里面。 */
  sites: boolean;
  cache: boolean;
}

const EVERYTHING: ClearChoice = { history: true, sites: true, cache: true };

/** 有一项没清掉就拒绝，其余的照常清除。 */
export async function clearBrowsing({ history, sites, cache }: ClearChoice): Promise<void> {
  const [cleared] = await Promise.all([
    history ? clearVisits() : true,
    sites || cache ? native.browser.clearData({ cookies: sites, storage: sites, cache }) : null,
  ]);
  if (!cleared) throw new BridgeError("internal", "history is not cleared");
}

/** 有标签页开着。 */
let inUse = false;
/** 可能有上次留下的数据；应用刚启动时不知道上次清过没有，按有算。 */
let leftover = true;
let clearing: Promise<void> | null = null;

/**
 * 第一个标签页出现时调用，等它完成再创建网页：上次没来得及清除的先清掉，正在清除的等它做完，然后读出历史。
 * 不拒绝；没清掉的记进日志，下次再清。
 */
export function prepareBrowser(): Promise<void> {
  if (!inUse && leftover && untracked(clearsOnExit)) startClearing();
  inUse = true;
  return (clearing ?? Promise.resolve()).then(loadVisits);
}

/** 最后一个标签页关闭后调用。 */
export function browserEmptied(): void {
  inUse = false;
  leftover = true;
  if (untracked(clearsOnExit)) startClearing();
}

function startClearing(): void {
  clearing ??= clearLeftover().finally(() => {
    clearing = null;
  });
}

async function clearLeftover(): Promise<void> {
  // 刚关闭的网页组件要先卸下，免得它在清除之后又写入数据。
  await new Promise((resolve) => setTimeout(resolve, 0));
  try {
    await clearBrowsing(EVERYTHING);
    leftover = false;
  } catch (error) {
    logFailure(bridge, "browser.clearData", error);
  }
}
