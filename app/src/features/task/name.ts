// 任务怎么称呼：没有文件名时用链接代替。
import { t } from "../../i18n";
import { HOST_TEXT_HIDDEN } from "./failure";

const WEB_LINK = /^(?:https?|s?ftps?):/i;

/** 商店版没有 P2P 功能。连着的主机上可能有别处建的这类任务，它们的链接不显示。 */
export const linkShown = (url: string): boolean => !HOST_TEXT_HIDDEN || WEB_LINK.test(url);

export const nameOrLink = (name: string, url: string): string =>
  name || (url === "" || linkShown(url) ? url : t("appTaskNamePending"));
