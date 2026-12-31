// 插件页面脚本：谁在这部手机上同意过、主机现在提供什么、交给外壳哪些。
// 源码只在内存里，逐条核对 sha256 后整体下发；取不到或对不上的插件沿用上次下发的，撤销同意与停用的立即拿掉。
import { signal, untracked } from "nsh";
import { bridge, type BrowserScript, native } from "../../../bridge";
import { sha256Hex } from "../../../shared/files";
import {
  fingerprintOf,
  type PageScriptIndexEntry,
  parsePageScriptSource,
  parsePageScriptsIndex,
} from "../../../shared/pageScripts";
import { METHOD, type PluginDto } from "../../../shared/protocol";
import type { SessionRpc } from "../../../store";
import { logFailure } from "../../../store/log";
import { pluginState } from "../../plugins/manage/state";
import { scriptStore } from "./store";

interface Held {
  entry: PageScriptIndexEntry;
  code: string;
}

/** 同意过的插件；读过一次之后以内存为准，撤销不等写盘就生效。 */
const consented = signal<ReadonlySet<string>>(new Set());
let loading: Promise<void> | undefined;
/** 本机主机上正常运行的插件；还没拿到过插件列表时为 null。 */
let running: ReadonlySet<string> | null = null;
/** 插件 → 上次取齐并核对过的脚本。 */
const held = new Map<string, readonly Held[]>();
/** 上次交给外壳的清单；null 表示还没交过，或没交成（外壳里可能还留着重启界面之前的脚本）。 */
let sent: string | null = null;

export function loadConsents(): Promise<void> {
  loading ??= scriptStore.loadApprovals().then(
    (approvals) => consented.set(new Set(Object.keys(approvals))),
    (error: unknown) => {
      loading = undefined;
      logFailure(bridge, "browser.scripts.read", error);
    },
  );
  return loading;
}

/** 响应式。 */
export const hasConsent = (identity: string): boolean => consented().has(identity);

function allowed(identity: string): boolean {
  return untracked(consented).has(identity) && (running?.has(identity) ?? true);
}

/** 插件脚本的调用到达时，这个插件此刻还能不能办事。 */
export async function isAllowed(identity: string): Promise<boolean> {
  await loadConsents();
  return allowed(identity);
}

/** 这个插件上次取齐并核对过的脚本；是否还被同意另查。 */
export const scriptsOf = (identity: string): readonly PageScriptIndexEntry[] =>
  held.get(identity)?.map(({ entry }) => entry) ?? [];

export async function approve(identity: string, name: string): Promise<void> {
  await loadConsents();
  await scriptStore.approve(identity, name, Date.now());
  consented.set(new Set(untracked(consented)).add(identity));
}

/** 撤销同意（或插件卸载了）：先从外壳里拿掉，再删掉记录与它存的数据。 */
export async function revoke(identity: string): Promise<void> {
  await loadConsents();
  held.delete(identity);
  const rest = new Set(untracked(consented));
  rest.delete(identity);
  consented.set(rest);
  await Promise.all([deliver(), scriptStore.revoke(identity)]);
}

async function deliver(): Promise<void> {
  const active = [...held].flatMap(([identity, scripts]) => (allowed(identity) ? scripts : []));
  const signature = JSON.stringify(active.map(({ entry }) => [entry.identity, entry.id, fingerprintOf(entry)]));
  if (signature === sent) return;
  sent = signature;
  const scripts: BrowserScript[] = active.map(({ entry, code }) => ({
    identity: entry.identity,
    id: entry.id,
    version: entry.pluginVersion,
    matches: entry.matches,
    excludeMatches: entry.excludeMatches,
    runAt: entry.runAt,
    world: entry.world,
    allFrames: entry.allFrames,
    code,
  }));
  try {
    await native.browser.setScripts({ scripts });
  } catch (error) {
    if (sent === signature) sent = null;
    logFailure(bridge, "browser.setScripts", error);
  }
}

/** 本机主机的插件列表变了：停用、待授权、被撤回的马上拿掉，不等重新取索引。 */
export async function noticePlugins(plugins: readonly PluginDto[]): Promise<void> {
  running = new Set(plugins.filter((plugin) => pluginState(plugin) === "running").map(({ identity }) => identity));
  await loadConsents();
  if (sent !== null) await deliver();
}

async function fetchOne(rpc: SessionRpc, entry: PageScriptIndexEntry, before: readonly Held[] = []): Promise<Held> {
  // 摘要没变就是同一份源码，上次已经核对过。
  const known = before.find((item) => item.entry.id === entry.id && item.entry.sha256 === entry.sha256);
  if (known) return { entry, code: known.code };
  const { identity, id, sha256 } = entry;
  const source = parsePageScriptSource(await rpc.call(METHOD.DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE, { identity, id }));
  if (
    source === null ||
    source.identity !== identity ||
    source.id !== id ||
    source.sha256 !== sha256 ||
    sha256Hex(source.code) !== sha256
  ) {
    throw new Error("sha256 mismatch");
  }
  return { entry, code: source.code };
}

/** 一个插件的脚本要么整组换上，要么整组沿用上次的。 */
async function fetchScripts(rpc: SessionRpc, entries: readonly PageScriptIndexEntry[]): Promise<void> {
  const approved = untracked(consented);
  const wanted = new Map<string, PageScriptIndexEntry[]>();
  for (const entry of entries) {
    if (!approved.has(entry.identity)) continue;
    const list = wanted.get(entry.identity);
    if (list) list.push(entry);
    else wanted.set(entry.identity, [entry]);
  }
  // 索引里没有了：插件停用、卸载或不再带页面脚本。
  for (const identity of held.keys()) if (!wanted.has(identity)) held.delete(identity);
  await Promise.all(
    [...wanted].map(async ([identity, list]) => {
      try {
        held.set(identity, await Promise.all(list.map((entry) => fetchOne(rpc, entry, held.get(identity)))));
      } catch (error) {
        logFailure(bridge, "browser.scripts.source", error);
      }
    }),
  );
}

/** `rpc` 是本机主机的。 */
export async function syncScripts(rpc: SessionRpc): Promise<void> {
  await loadConsents();
  if (untracked(consented).size === 0) {
    held.clear();
    await deliver();
    return;
  }
  const [index, plugins] = await Promise.allSettled([
    rpc.call(METHOD.DAEMON_PLUGIN_PAGE_SCRIPTS),
    rpc.daemon.plugin.list(),
  ]);
  if (plugins.status === "fulfilled") {
    const installed = new Set(plugins.value.map(({ identity }) => identity));
    await Promise.all([...untracked(consented)].filter((identity) => !installed.has(identity)).map(revoke));
    await noticePlugins(plugins.value);
  }
  const parsed = index.status === "fulfilled" ? parsePageScriptsIndex(index.value) : null;
  if (parsed === null) {
    logFailure(bridge, "daemon.plugin.pageScripts", index.status === "rejected" ? index.reason : new Error("invalid index"));
  } else {
    await fetchScripts(rpc, parsed.scripts);
  }
  await deliver();
}
