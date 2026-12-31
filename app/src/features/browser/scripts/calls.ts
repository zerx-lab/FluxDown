// 插件脚本里的 `fluxdown.*`：来源只认外壳给出的 identity，校验、大小与限流同扩展。
import { matchesPage } from "../../../../scripts/sniffer/match-pattern";
import { bridge, native } from "../../../bridge";
import { type BridgeResponse, createBridge, MAX_MESSAGE_BYTES, type PageScriptIndexEntry } from "../../../shared/pageScripts";
import { METHOD, type PluginPageInvokeResultDto } from "../../../shared/protocol";
import { logFailure } from "../../../store/log";
import type { ScriptCall } from "../component";
import { send } from "../tabs";
import { onLocal } from "./local";
import { scriptStore } from "./store";
import { isAllowed, scriptsOf } from "./sync";

/** 桥按数字认标签页；界面的标签页 id 是字符串，在这里对号。 */
const tabIds: string[] = [];
function tabNumber(tabId: string): number {
  const found = tabIds.indexOf(tabId);
  return found >= 0 ? found : tabIds.push(tabId) - 1;
}

const handle = createBridge({
  extensionId: "",
  identityForToken: async (identity) => ((await isAllowed(identity)) ? identity : null),
  now: () => Date.now(),
  async download({ tabId, url, filename, referrer, pageReferrer, headers }) {
    // 插件没指定来源页时不带 `referer`，外壳按默认规则补：带了会被当成插件指定的，按扩展名选设备就失效。
    const item = { url, fileName: filename ?? null, size: null, headers, ...(pageReferrer ? {} : { referer: referrer }) };
    await native.browser.download({ tabId: tabIds[tabId!]!, items: [item] });
    return { ok: true };
  },
  async addMedia({ tabId, items }) {
    send(tabIds[tabId]!, "addMedia", {
      items: items.map(({ url, title, mime }) => ({ url, title: title ?? null, mime: mime ?? null })),
    });
    return items.length;
  },
  async invoke(identity, name, args, pageUrl) {
    try {
      const { value } = await onLocal((rpc) =>
        rpc.call<PluginPageInvokeResultDto>(METHOD.DAEMON_PLUGIN_PAGE_INVOKE, { identity, name, args, pageUrl }),
      );
      return { ok: true, value };
    } catch (error) {
      return { ok: false, message: error instanceof Error ? error.message : String(error) };
    }
  },
  storage: { get: scriptStore.storageGet, set: scriptStore.storageSet, remove: scriptStore.storageRemove },
});

/** 去掉路径，只比协议、主机与端口。 */
const wholeSite = (pattern: string): string => pattern.replace(/^([^:]*:\/\/[^/]*)\/.*$/, "$1/*");

/**
 * 这条脚本能不能在 `url` 上运行。内嵌框架只给得出来源加 `/`，分不清是不是网站首页，这时只比网站，
 * 排除项也只认排除整个网站的。
 */
function runsOn({ matches, excludeMatches }: PageScriptIndexEntry, url: string): boolean {
  if (!/^https?:\/\/[^/?#]+\/$/.test(url)) return matchesPage(url, matches, excludeMatches);
  return matchesPage(url, matches.map(wholeSite), excludeMatches.filter((pattern) => pattern === wholeSite(pattern)));
}

async function answer(tabId: string, call: ScriptCall): Promise<BridgeResponse> {
  // 字符数超了字节数一定超，不必先解析。
  if (call.message.length > MAX_MESSAGE_BYTES) return { ok: false, error: "message too large" };
  let message: unknown;
  try {
    message = JSON.parse(call.message);
  } catch {
    return { ok: false, error: "invalid message" };
  }
  if (typeof message !== "object" || message === null || Array.isArray(message)) {
    return { ok: false, error: "invalid message" };
  }
  if (!scriptsOf(call.identity).some((entry) => runsOn(entry, call.url))) {
    return { ok: false, error: "page scripts are not enabled for this page" };
  }
  // 扩展靠令牌认插件；这里外壳已经按脚本环境认定，脚本自报的一律换掉。
  return handle({ ...message, token: call.identity }, { url: call.url, tab: { id: tabNumber(tabId) } });
}

/** 标签页暂时没有网页组件时的答复，接上后补发；网页换过页的由外壳丢弃。 */
const late = new Map<string, { id: string; reply: string }[]>();
/** 外壳每个标签页最多这么多在途调用。 */
const MAX_LATE = 64;

export async function handleScriptCall(tabId: string, call: ScriptCall): Promise<void> {
  let reply: string;
  try {
    reply = JSON.stringify(await answer(tabId, call));
  } catch (error) {
    logFailure(bridge, "browser.scriptCall", error);
    reply = JSON.stringify({ ok: false, error: "internal error" } satisfies BridgeResponse);
  }
  const answered = { id: call.id, reply };
  if (!send(tabId, "scriptReply", answered)) late.set(tabId, [...(late.get(tabId) ?? []), answered].slice(-MAX_LATE));
}

export function flushScriptReplies(tabId: string): void {
  const waiting = late.get(tabId);
  if (waiting === undefined) return;
  late.delete(tabId);
  for (const reply of waiting) send(tabId, "scriptReply", reply);
}
