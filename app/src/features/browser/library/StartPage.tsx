// 新标签页：输入框、书签和最近访问，没有别的。
import type { JSX } from "nsh";
import { safeArea, Scroll, View } from "nsh";
import { t } from "../../../i18n";
import { EmptyState, Icon, isLargeText, isWide, PAGE_COLUMN, PAGE_MARGIN, SectionHeader, Text } from "../../../ui";
import { ResultRow } from "../../search/ResultRow";
import { shortUrl, siteOf } from "../address";
import type { LibraryPart } from "./LibrarySheet";
import { visits, visitsReady } from "./history";
import { bookmarks, type SavedPage } from "./library";
import { SiteMark } from "./SiteMark";

export interface StartPageProps {
  /** 无痕标签页不列出历史，说明哪些会清除。 */
  incognito: boolean;
  /** 点了输入框，由主页面打开输入页。 */
  onAddress: () => void;
  /** 查看全部书签或历史，由主页面打开面板。 */
  onLibrary: (part: LibraryPart) => void;
  onVisit: (url: string) => void;
}

const BOOKMARK_LINES = 2;
const RECENT = 8;

/** 铺满放它的容器，自己滚动。 */
export function StartPage(props: StartPageProps): JSX.Element {
  const columns = () => (isWide() ? 8 : isLargeText() ? 3 : 4);
  const saved = () => bookmarks().slice(0, columns() * BOOKMARK_LINES);
  const recent = () => (props.incognito ? [] : visits().slice(0, RECENT));
  return (
    <View class="absolute inset-0 bg-background" testID="browser-start">
      <Scroll class="flex-1" keyboardShouldPersistTaps="handled">
        <View style={{ paddingBottom: safeArea().bottom + 16 }}>
          <View class={`pb-2 pt-4 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <View
              class="min-h-12 flex-row items-center gap-2 rounded-control bg-muted px-3 py-2 transition-colors duration-120 ease-out active:bg-border"
              accessible
              focusable
              role="button"
              accessibilityLabel={t("appBrowserAddress")}
              onPress={() => props.onAddress()}
              testID="browser-start-address"
            >
              <Icon name="search" size={20} tone="muted" />
              <Text tone="muted" class="min-w-0 flex-1">
                {t("appBrowserAddress")}
              </Text>
            </View>
          </View>
          <If when={saved().length > 0}>
            <View class={`pt-2 ${PAGE_COLUMN}`}>
              <SectionHeader
                title={t("appBrowserBookmarks")}
                action={{ label: t("appBrowserAllBookmarks"), onPress: () => props.onLibrary("bookmarks") }}
              />
              <View class="flex-row flex-wrap items-start px-2 @[600px]:px-4">
                <Each of={saved()} key={(page) => page.url}>
                  {(page) => <BookmarkTile page={page()} width={`${100 / columns()}%`} onPress={() => props.onVisit(page().url)} />}
                </Each>
              </View>
            </View>
          </If>
          <If when={recent().length > 0}>
            <View class="pt-2">
              <View class={PAGE_COLUMN}>
                <SectionHeader
                  title={t("appBrowserRecent")}
                  action={{ label: t("appBrowserAllHistory"), onPress: () => props.onLibrary("history") }}
                />
              </View>
              <Each of={recent()} key={(page) => page.url}>
                {(page) => (
                  <ResultRow
                    title={page().title || siteOf(page().url)}
                    query=""
                    leading={<SiteMark url={page().url} size="row" />}
                    detail={shortUrl(page().url)}
                    onPress={() => props.onVisit(page().url)}
                    testID={`recent:${page().url}`}
                  />
                )}
              </Each>
            </View>
          </If>
          <If when={props.incognito}>
            <EmptyState icon="eye-off" title={t("appBrowserIncognitoTitle")} message={t("appBrowserIncognitoMessage")} />
          </If>
          <If when={!props.incognito && visitsReady() && saved().length === 0 && recent().length === 0}>
            <EmptyState icon="globe" title={t("appBrowserEmptyTitle")} message={t("appBrowserEmptyMessage")} />
          </If>
        </View>
      </Scroll>
    </View>
  );
}

function BookmarkTile(props: { page: SavedPage; width: `${number}%`; onPress: () => void }): JSX.Element {
  const name = () => props.page.title || siteOf(props.page.url);
  return (
    <View
      class="items-center gap-1.5 rounded-control px-1 py-2 transition-colors duration-120 ease-out active:bg-muted"
      style={{ width: props.width }}
      accessible
      focusable
      role="button"
      accessibilityLabel={`${name()}, ${siteOf(props.page.url)}`}
      onPress={() => props.onPress()}
      testID={`tile:${props.page.url}`}
    >
      <SiteMark url={props.page.url} size="tile" />
      <Text variant="caption" lines={2} align="center" class="self-stretch">
        {name()}
      </Text>
    </View>
  );
}
