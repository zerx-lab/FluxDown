// 长按网页内容后能做什么：按落点给出链接、图片与音视频的动作。
import { type BrowserDownloadItem, native } from "../../../bridge";
import { type MessageKey, t } from "../../../i18n";
import { reasonOf, router, toast } from "../../../shell";
import type { IconName } from "../../../ui";
import { isPage } from "../address";
import type { PagePress } from "../component";
import { type BrowserTab, openTab, showTab, tabs } from "../tabs";
import { linkOf, namesOf } from "./labels";
import { mediaOf, sourceAt } from "./resources";

declare module "../../../shell/routes" {
  interface Sheets {
    /** 长按网页内容后的菜单。 */
    pagePress: { tabId: string; press: PagePress };
  }
}

export const showPressMenu = (tab: Pick<BrowserTab, "id">, press: PagePress): void =>
  router.present({ name: "pagePress", tabId: tab.id, press });

export interface PressAction {
  id: string;
  label: string;
  icon: IconName;
  run: () => void;
}

/** 落点上的一样东西：链接、图片或音视频。 */
export interface PressTarget {
  title: string;
  /** null：没有可看的地址（网页在内存里生成的图片）。 */
  url: string | null;
  /** 链接文字，或音视频的名称。 */
  text: string | null;
  /** 受 DRM 保护：只说明，不能下载。 */
  protected: boolean;
  actions: readonly PressAction[];
}

const attempt = (work: Promise<unknown>): void => {
  work.catch((error: unknown) => toast.show({ tone: "error", text: reasonOf(error) }));
};

const download = (tabId: string, item: BrowserDownloadItem): void => attempt(native.browser.download({ tabId, items: [item] }));

/** 长按只给出地址，名字与大小都不知道。 */
const unknownFile = (url: string): BrowserDownloadItem => ({ url, fileName: null, size: null });

const copy = (text: string): void => attempt(native.clipboard.write({ text }).then(() => toast.show({ text: t("detailLogCopied") })));

const copyAction = (id: string, label: MessageKey, text: string): PressAction => ({
  id,
  label: t(label),
  icon: "copy",
  run: () => copy(text),
});

/** 图片外面常包着链接，这时两样都给出，链接在前。 */
export function pressTargets(tabId: string, { link, image, imageInMemory, media, text }: PagePress): PressTarget[] {
  const targets: PressTarget[] = [];
  if (link !== null && link !== image) targets.push(linkTarget(tabId, link, text));
  if (image !== null) targets.push(imageTarget(tabId, image, imageInMemory));
  if (media !== null) targets.push(mediaTarget(tabId, media));
  return targets;
}

function linkTarget(tabId: string, url: string, text: string | null): PressTarget {
  const openBehind = () => {
    const id = openTab(url, { opener: tabId, foreground: false });
    toast.show({ text: t("appPressOpenedBehind"), action: { label: t("appPressShowTab"), onPress: () => showTab(id) } });
  };
  const actions: PressAction[] = [];
  // `magnet:` 等链接不是网页，只能下载。
  if (isPage(url)) {
    actions.push(
      { id: "open", label: t("appPressOpen"), icon: "app-window", run: () => openTab(url, { opener: tabId }) },
      { id: "behind", label: t("appPressOpenBehind"), icon: "layers", run: openBehind },
    );
  }
  actions.push(
    { id: "download", label: t("appPressDownloadLink"), icon: "download", run: () => download(tabId, unknownFile(url)) },
    copyAction("copy", "detailActionCopyLink", url),
  );
  if (text !== null) actions.push({ id: "text", label: t("appPressCopyText"), icon: "type", run: () => copy(text) });
  actions.push({ id: "share", label: t("mobileShareLink"), icon: "share-2", run: () => attempt(native.files.share({ text: url })) });
  return { title: t("appPressLink"), url, text, protected: false, actions };
}

/** `inMemory`：`url` 只是向网页取图的凭据，打不开也不能给别人，只能下载。 */
function imageTarget(tabId: string, url: string, inMemory: boolean): PressTarget {
  const save: PressAction = {
    id: "image-download",
    label: t("appPressDownloadImage"),
    icon: "download",
    run: () => download(tabId, unknownFile(url)),
  };
  return {
    title: t("categoryImage"),
    url: inMemory ? null : url,
    text: null,
    protected: false,
    actions: inMemory
      ? [save]
      : [
          save,
          { id: "image-open", label: t("appPressViewImage"), icon: "image", run: () => openTab(url, { opener: tabId }) },
          copyAction("image-copy", "appPressCopyImage", url),
        ],
  };
}

/** 名称与资源列表里的一致。 */
function mediaTarget(tabId: string, url: string): PressTarget {
  const page = mediaOf(tabId);
  const source = sourceAt(tabId, url);
  const item = page.items.find(({ sources }) => sources.some(({ rendition }) => rendition === source?.rendition));
  const name = item && namesOf(page, tabs().find(({ id }) => id === tabId)?.title ?? "").get(item.key);
  const audio = source?.resource.kind === "audio";
  const locked = source?.resource.protected === true;
  const copyAddress = copyAction("media-copy", audio ? "appPressCopyAudio" : "appPressCopyVideo", url);
  const save: PressAction = {
    id: "media-download",
    label: t(audio ? "appPressDownloadAudio" : "appPressDownloadVideo"),
    icon: "download",
    // 带音轨的用资源自己的地址：外壳按它补音轨。
    run: () =>
      download(tabId, linkOf(source && source.resource.audioUrl !== null ? source.resource : { url, size: source?.resource.size ?? null, audioUrl: null }, name)),
  };
  return {
    title: t(audio ? "categoryAudio" : "categoryVideo"),
    url,
    text: name?.text ?? null,
    protected: locked,
    actions: locked ? [copyAddress] : [save, copyAddress],
  };
}
