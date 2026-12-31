// 点了视频上的下载按钮：认得出是哪一个就直接打开新建下载，认不准时交给资源列表（DESIGN §16.4）。
import { untracked } from "nsh";
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { reasonOf, toast } from "../../../shell";
import { tabs } from "../tabs";
import { linkOf, namesOf } from "./labels";
import { itemsAt, mediaOf, tappedSource } from "./resources";

/**
 * `urls` 是这个视频正在用的地址，来自网页，只用来在已经发现的资源里找。
 * 要打开资源面板时返回应排在前面的条目（可能为空）；不用打开时返回 null。
 */
export function tapMedia(tabId: string, urls: readonly string[]): readonly string[] | null {
  return untracked(() => {
    const matched = itemsAt(tabId, urls);
    const [item, ...more] = matched;
    if (item === undefined || more.length > 0) return matched.map(({ key }) => key);
    if (item.protected) {
      toast.show({ tone: "warning", text: t("appMediaProtected") });
      return null;
    }
    const page = mediaOf(tabId);
    const source = tappedSource(page, item, urls);
    // 名称跟着实际下载的那一档。
    const picked = { ...page, chosen: new Map(page.chosen).set(item.key, source.rendition) };
    const name = namesOf(picked, tabs().find(({ id }) => id === tabId)?.title ?? "").get(item.key);
    native.browser
      .download({ tabId, items: [linkOf(source.resource, name)] })
      .catch((error: unknown) => toast.show({ tone: "error", text: reasonOf(error) }));
    return null;
  });
}
