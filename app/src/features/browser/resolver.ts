// 当前主机上能解析这个网页的插件：「更多」与资源面板用它把网页地址交给新建下载（DESIGN §16.4）。
import { native } from "../../bridge";
import type { PluginDto } from "../../shared/protocol";
import { urlGlobMatch } from "../../shared/glob";
import { reasonOf, toast } from "../../shell";
import { daemonField } from "../../store";
import { pluginName } from "../plugins/manage/state";
import { isPage } from "./address";

/**
 * 命中本页、已启用且加载成功的解析插件的名称；没有时为 null。在绑定里读取。
 * 匹配与引擎一致；命中几个时与引擎的候选次序一样，取标识最小的。
 */
export function resolverName(url: string | null): string | null {
  if (url === null || !isPage(url)) return null;
  let found: PluginDto | undefined;
  for (const plugin of daemonField("plugins") ?? []) {
    if (!plugin.enabled || plugin.loadStatus !== "Loaded") continue;
    if (found !== undefined && found.identity <= plugin.identity) continue;
    if (plugin.resolverUrls.some((pattern) => urlGlobMatch(pattern, url))) found = plugin;
  }
  return found === undefined ? null : pluginName(found);
}

let sending = false;

/**
 * 网页地址走内置浏览器的下载：外壳补上 Cookie、UA 与来源页，再打开新建下载，要登录才能解析的网站用得上。
 * 上一次还没答复时不重复发。
 */
export function resolvePage(tabId: string, url: string): void {
  if (sending) return;
  sending = true;
  native.browser
    .download({ tabId, items: [{ url, fileName: null, size: null }] })
    .catch((error: unknown) => toast.show({ tone: "error", text: reasonOf(error) }))
    .finally(() => {
      sending = false;
    });
}
