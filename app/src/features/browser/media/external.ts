// 网页要打开其他应用：先由用户确认，写明应用与发起的网站（DESIGN §16.5）。
import { t } from "../../../i18n";
import { confirm } from "../../../shell";
import type { ExternalRequest } from "../component";
import { siteOfTab } from "./handoff";

/** 拒绝之后这么久内，同一个标签页里的同一个发起者不经点按再要求打开应用时直接拒绝。 */
const QUIET_MS = 30_000;

/** 被拒绝的发起者，以及直接拒绝到什么时候。 */
const refused = new Map<string, number>();

/** 正在问的一个。网页可能连发几次，外壳只认最后一次。 */
let asking: { tabId: string; text: string; answer: (allow: boolean) => void } | null = null;

/** `answer` 必定调用一次。 */
export function askExternal(tabId: string, request: ExternalRequest, answer: (allow: boolean) => void): void {
  const site = siteOfTab(tabId);
  // 只挡网页自己反复发起的：用户点的链接（包括误点了取消之后再点）照样询问。
  const asker = JSON.stringify([tabId, site, request.mainFrame]);
  for (const [key, until] of refused) if (until <= Date.now()) refused.delete(key);
  if (!request.byUser && refused.has(asker)) {
    answer(false);
    return;
  }
  const { title, message } = question(site, request);
  const text = `${title}\n${message}`;
  if (asking !== null) {
    // 问的是同一件事就换成新的请求；否则用户答应的不是它，不能打开。
    if (asking.tabId === tabId && asking.text === text) {
      asking.answer(false);
      asking.answer = answer;
    } else {
      answer(false);
    }
    return;
  }
  const current = { tabId, text, answer };
  asking = current;
  void confirm({ title, message, actions: [{ id: "open", label: t("mobileNotifActionOpen") }] }).then(
    (choice) => {
      asking = null;
      if (choice === null) refused.set(asker, Date.now() + QUIET_MS);
      current.answer(choice === "open");
    },
  );
}

/** 系统不一定说得出应用的名字，这时写出要打开的地址。嵌入的内容不能写成是这个网站要求的。 */
function question(site: string, { appLabel, mainFrame, url }: ExternalRequest): { title: string; message: string } {
  if (appLabel !== null) {
    return {
      title: t("appExternalTitle", { app: appLabel }),
      message: mainFrame ? t("appExternalMessage", { site }) : t("appExternalEmbedded"),
    };
  }
  const address = addressOf(url);
  return {
    title: t("appExternalTitleUnknown"),
    message: mainFrame ? t("appExternalMessageUnknown", { site, address }) : t("appExternalEmbeddedUnknown", { address }),
  };
}

/** 去掉参数：又长又看不懂，还可能带着登录信息。 */
const addressOf = (url: string): string => url.replace(/[?#].*$/, "").slice(0, 80);
