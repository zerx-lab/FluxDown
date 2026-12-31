// 「更多」菜单：对这个网页的动作，以及书签、设置与离开。
import type { JSX } from "nsh";
import { native } from "../../bridge";
import { t } from "../../i18n";
import { openOutside, reasonOf, router, toast } from "../../shell";
import { type ActionEntry, ActionMenu, IconButton, isWide } from "../../ui";
import { withoutLogin } from "./address";
import { BROWSER_SETTINGS_PAGE, isBookmarked, toggleBookmark } from "./library";
import { resolvePage, resolverName } from "./resolver";
import { type BrowserTab, isLoading, send, setDesktopSite } from "./tabs";

export interface MoreMenuProps {
  tab: BrowserTab | null;
  onFind: () => void;
  onLinks: () => void;
  onLibrary: () => void;
  onLeave: () => void;
}

export function MoreMenu(props: MoreMenuProps): JSX.Element {
  return (
    <ActionMenu
      placement={isWide() ? "bottom" : "top"}
      items={[...pageItems(props), ...browserItems(props)]}
      trigger={<IconButton icon="ellipsis-vertical" label={t("detailActionMore")} testID="browser-more" />}
    />
  );
}

function pageItems(props: MoreMenuProps): ActionEntry[] {
  const tab = props.tab;
  const url = tab?.url ?? null;
  if (tab === null || url === null) return [];
  const { id, title } = tab;
  const marked = isBookmarked(url);
  const resolver = resolverName(url);
  return [
    ...(isWide() ? [] : moveItems(tab)),
    {
      id: "bookmark",
      label: marked ? t("appWebBookmarkRemove") : t("appWebBookmarkAdd"),
      icon: "bookmark",
      onSelect: () => {
        toggleBookmark(url, title);
        toast.show({ text: marked ? t("appWebBookmarkRemoved") : t("appWebBookmarkAdded") });
      },
    },
    ...(resolver === null
      ? []
      : [{ id: "resolve", label: t("appBrowserResolve", { name: resolver }), icon: "package-2" as const, onSelect: () => resolvePage(id, url) }]),
    ...(tab.problem === null
      ? [
          { id: "find", label: t("appWebFind"), icon: "text-search" as const, onSelect: () => props.onFind() },
          { id: "links", label: t("appWebLinks"), icon: "list-checks" as const, onSelect: () => props.onLinks() },
        ]
      : []),
    {
      id: "desktop",
      label: t("appWebDesktop"),
      icon: "monitor",
      checked: tab.desktopSite,
      onSelect: () => setDesktopSite(id, !tab.desktopSite),
    },
    { id: "share", label: t("detailActionShare"), icon: "share-2", onSelect: () => void share(url) },
    { id: "system", label: t("appWebSystem"), icon: "external-link", onSelect: () => void openOutside(url) },
    "divider",
  ];
}

/** 宽屏时这两项直接在工具栏上。 */
function moveItems(tab: BrowserTab): ActionEntry[] {
  const { id } = tab;
  return [
    ...(tab.navigation?.canGoForward
      ? [{ id: "forward", label: t("appWebForward"), icon: "arrow-right" as const, onSelect: () => send(id, "forward") }]
      : []),
    isLoading(tab)
      ? { id: "stop", label: t("progressWindowStop"), icon: "x", onSelect: () => send(id, "stop") }
      : { id: "reload", label: t("btGuardReload"), icon: "rotate-cw", onSelect: () => send(id, "reload") },
    "divider",
  ];
}

function browserItems(props: MoreMenuProps): ActionEntry[] {
  return [
    { id: "library", label: t("appWebLibrary"), icon: "history", onSelect: () => props.onLibrary() },
    {
      id: "settings",
      label: t("appWebSettings"),
      icon: "settings",
      onSelect: () => router.push({ name: "settings", page: BROWSER_SETTINGS_PAGE }),
    },
    { id: "leave", label: t("appWebLeave"), icon: "log-out", onSelect: () => props.onLeave() },
  ];
}

async function share(url: string): Promise<void> {
  try {
    await native.files.share({ text: withoutLogin(url) });
  } catch (error) {
    toast.show({ tone: "error", text: reasonOf(error) });
  }
}
