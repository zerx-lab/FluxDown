/**
 * MAIN world 页面钩子（entrypoints/page-hooks.content.ts，`registration: "runtime"`）的动态注册。
 *
 * 钩子必须在 document_start 赶在页面脚本之前装好，那时页面里拿不到远程规则与站点配置；所以「哪些站点不装钩子」
 * 由后台换算成 excludeMatches，注册时交给浏览器判定。来源两处：规则引擎的 hooks 规则（page 阶段
 * `{ kind: "hooks", mode: "off" }`），以及站点配置里嗅探与视频浮钮都关掉的站点（钩子只服务这两项）。
 * 全局嗅探与浮钮都关时整个注销。规则变化（onEngineChanged）、设置或站点配置变化（onSettingsChanged）后
 * 重新对齐注册；后台每次启动也对齐一次（扩展更新会清掉动态注册，且启动时的引擎可能还只是随包规则）。
 */
import { browser, type Browser } from "wxt/browser";
import { parseHostPattern } from "@/rules/glob";
import { logWarn } from "@/utils/error-log";
import { hookDemandOf, hooklessProfileHosts, profileFor, profileNeedsHooks } from "@/utils/site-profiles";
import { hostOf } from "@/rules/url";
import { engineSettled, getEngine, onEngineChanged } from "./rules-store";
import { getCachedProfiles, getCachedSettings, onSettingsChanged, peekCachedProfiles, peekCachedSettings } from "./settings-cache";

const SCRIPT_ID = "fluxdown-page-hooks";
/** WXT 内容脚本产物路径（与 probe.ts 的补注入同一文件）。 */
export const HOOKS_FILE = "content-scripts/page-hooks.js";

/**
 * 站点配置层面这个页面要不要钩子（probe 补注入用，与下方 excludeMatches 同一口径）。
 * 设置缓存还没就绪时按需要处理：多装一次钩子只是回到旧行为。
 */
export function siteWantsHooks(url: string): boolean {
  const settings = peekCachedSettings();
  const profiles = peekCachedProfiles();
  if (!settings || !profiles) return true;
  return profileNeedsHooks(hookDemandOf(settings), profileFor(profiles, hostOf(url)).profile);
}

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
  const [settings, profiles] = await Promise.all([getCachedSettings(), getCachedProfiles()]);
  const demand = hookDemandOf(settings);
  const [current] = await browser.scripting.getRegisteredContentScripts({ ids: [SCRIPT_ID] });
  if (!demand.sniff && !demand.floatButton) {
    if (current) await browser.scripting.unregisterContentScripts({ ids: [SCRIPT_ID] });
    return;
  }
  const ruleHosts = getEngine().hooklessHosts();
  const ruleExclude = excludeMatchesOf(ruleHosts);
  const exclude = excludeMatchesOf([...ruleHosts, ...hooklessProfileHosts(profiles, demand)]);
  if (current && sameList(current.excludeMatches, exclude) && current.js?.length === 1) return;
  if (current) await browser.scripting.unregisterContentScripts({ ids: [SCRIPT_ID] });
  try {
    await browser.scripting.registerContentScripts([scriptOf(exclude)]);
  } catch (e) {
    // 某条模式被浏览器拒收时整个注册失败：先退回只排除规则里的站点，再退回不排除，保证钩子在其余站点照常工作
    if (exclude.length === 0) throw e;
    logWarn("[FluxDown] page hooks register with excludes failed, retrying with fewer:", e);
    const fallback = sameList(ruleExclude, exclude) ? [] : ruleExclude;
    try {
      await browser.scripting.registerContentScripts([scriptOf(fallback)]);
    } catch (e2) {
      if (fallback.length === 0) throw e2;
      logWarn("[FluxDown] page hooks register with rule excludes failed, retrying without:", e2);
      await browser.scripting.registerContentScripts([scriptOf([])]);
    }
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
  onSettingsChanged(schedule);
  schedule();
}
