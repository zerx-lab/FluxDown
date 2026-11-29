/**
 * MAIN world 页面钩子（entrypoints/page-hooks.content.ts，`registration: "runtime"`）的动态注册。
 *
 * 钩子必须在 document_start 赶在页面脚本之前装好，那时页面里拿不到远程规则；所以「哪些站点不装钩子」
 * 由后台按规则引擎的 hooks 规则（page 阶段 `{ kind: "hooks", mode: "off" }`）换算成 excludeMatches，
 * 注册时交给浏览器判定。规则变化（onEngineChanged）后重新对齐注册；后台每次启动也对齐一次
 * （扩展更新会清掉动态注册，且启动时的引擎可能还只是随包规则）。
 */
import { browser, type Browser } from "wxt/browser";
import { parseHostPattern } from "@/rules/glob";
import { logWarn } from "@/utils/error-log";
import { engineSettled, getEngine, onEngineChanged } from "./rules-store";

const SCRIPT_ID = "fluxdown-page-hooks";
/** WXT 内容脚本产物路径（与 probe.ts 的补注入同一文件）。 */
export const HOOKS_FILE = "content-scripts/page-hooks.js";

/**
 * hooks 规则的 pageHost 模式 → match pattern。`example.com` 含子域（`*.` 在 Chrome / Firefox 都同时
 * 匹配裸域），`=example.com` 只匹配该主机；IP 地址只能精确匹配，IPv6 无法写成 match pattern，跳过。
 */
export function excludeMatchesOf(hosts: readonly string[]): string[] {
  const out = new Set<string>();
  for (const h of hosts) {
    const p = parseHostPattern(h);
    if (!p || p.domain.includes(":")) continue;
    const isIpv4 = /^\d{1,3}(?:\.\d{1,3}){3}$/.test(p.domain);
    out.add(p.exact || isIpv4 ? `*://${p.domain}/*` : `*://*.${p.domain}/*`);
  }
  return [...out].sort();
}

function sameList(a: readonly string[] | undefined, b: readonly string[]): boolean {
  const x = a ?? [];
  return x.length === b.length && [...x].sort().every((v, i) => v === b[i]);
}

function scriptOf(excludeMatches: string[]): Browser.scripting.RegisteredContentScript {
  return {
    id: SCRIPT_ID,
    js: [HOOKS_FILE],
    matches: ["<all_urls>"],
    ...(excludeMatches.length > 0 ? { excludeMatches } : {}),
    world: "MAIN",
    runAt: "document_start",
    allFrames: true,
    matchOriginAsFallback: true,
    persistAcrossSessions: true,
  };
}

async function reconcile(): Promise<void> {
  await engineSettled();
  const exclude = excludeMatchesOf(getEngine().hooklessHosts());
  const [current] = await browser.scripting.getRegisteredContentScripts({ ids: [SCRIPT_ID] });
  if (current && sameList(current.excludeMatches, exclude) && current.js?.length === 1) return;
  if (current) await browser.scripting.unregisterContentScripts({ ids: [SCRIPT_ID] });
  try {
    await browser.scripting.registerContentScripts([scriptOf(exclude)]);
  } catch (e) {
    // 某条模式被浏览器拒收时整个注册失败：退回不排除任何站点，保证钩子在其余站点照常工作
    if (exclude.length === 0) throw e;
    logWarn("[FluxDown] page hooks register with excludes failed, retrying without:", e);
    await browser.scripting.registerContentScripts([scriptOf([])]);
  }
}

let queue: Promise<void> = Promise.resolve();

function schedule(): void {
  queue = queue
    .then(reconcile)
    .catch((e) => logWarn("[FluxDown] page hooks registration failed:", e));
}

/** 由 startBackground 调用一次。 */
export function installPageHooksRegistration(): void {
  onEngineChanged(schedule);
  schedule();
}
