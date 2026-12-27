// 书签与历史：打开、改名、删除单条、清空。
import type { JSX } from "nsh";
import { batch, computed, List, safeArea, signal, untracked, View } from "nsh";
import { fmt, t } from "../../../i18n";
import { confirm, usePageState, useUnsaved } from "../../../shell";
import { animateNextUpdate } from "../../../theme/motion";
import { ActionMenu, Button, EmptyState, Field, IconButton, Segmented, Sheet, SheetAsks, Text } from "../../../ui";
import { ResultRow } from "../../search/ResultRow";
import { shortUrl, siteOf } from "../address";
import { clearVisits, removeVisit, visits } from "./history";
import { bookmarks, clearBookmarks, MAX_TITLE, putBookmark, removeBookmark, renameBookmark, type SavedPage } from "./library";
import { SiteMark } from "./SiteMark";

export type LibraryPart = "bookmarks" | "history";

export interface LibrarySheetProps {
  /** 正在看哪一段；null 是关闭。 */
  part: LibraryPart | null;
  onPart: (part: LibraryPart) => void;
  onClose: () => void;
  /** 打开网页之前会先调 `onClose`。 */
  onVisit: (url: string) => void;
}

const nameOf = (page: SavedPage): string => page.title || siteOf(page.url);

/** 一页只放一份。 */
export function LibrarySheet(props: LibrarySheetProps): JSX.Element {
  // 退场动画里仍是关闭前看的一段。
  let last: LibraryPart = "bookmarks";
  const part = computed(() => (last = props.part ?? last));
  const renaming = usePageState<SavedPage | null>("library-renaming", () => null);
  const name = usePageState("library-name", () => "");
  /** 刚删除的书签，可以放回原处。 */
  const removed = usePageState<{ page: SavedPage; index: number } | null>("library-removed", () => null);
  const failed = signal(false);

  const pages = () => (part() === "bookmarks" ? bookmarks() : visits());
  const open = (page: SavedPage) => {
    props.onClose();
    props.onVisit(page.url);
  };
  const rename = (page: SavedPage) =>
    batch(() => {
      name.set(nameOf(page));
      renaming.set(page);
      removed.set(null);
    });
  const renamed = () => {
    const page = renaming();
    const typed = name().trim();
    return page !== null && typed !== "" && typed !== nameOf(page);
  };
  const leave = useUnsaved(renamed, () => t("appBrowserRenameBookmark"));
  const backToList = () => leave(() => renaming.set(null));
  const save = () => {
    const page = untracked(renaming);
    if (page === null || untracked(name).trim() === "") return;
    batch(() => {
      renameBookmark(page.url, untracked(name));
      renaming.set(null);
    });
  };
  const remove = (page: SavedPage) => {
    animateNextUpdate();
    if (untracked(part) === "history") {
      removeVisit(page.url);
      return;
    }
    batch(() => {
      removed.set({ page, index: untracked(bookmarks).indexOf(page) });
      removeBookmark(page.url);
    });
  };
  const restore = ({ page, index }: { page: SavedPage; index: number }) => {
    animateNextUpdate();
    batch(() => {
      putBookmark(page, index);
      removed.set(null);
    });
  };
  const clear = async () => {
    const which = untracked(part);
    const n = untracked(pages).length;
    const answer = await confirm(
      which === "bookmarks"
        ? {
            title: t("appBrowserClearBookmarksAsk"),
            message: t("appBrowserClearBookmarksMessage", { n }),
            actions: [{ id: "clear", label: t("appBrowserClearBookmarks"), destructive: true }],
          }
        : {
            title: t("appBrowserClearHistoryAsk"),
            message: t("appBrowserClearHistoryMessage"),
            actions: [{ id: "clear", label: t("appBrowserClearHistory"), destructive: true }],
          },
    );
    if (answer === null) return;
    batch(() => {
      failed.set(false);
      removed.set(null);
    });
    if (which === "bookmarks") clearBookmarks();
    else if (!(await clearVisits())) failed.set(true);
  };

  return (
    <SheetAsks.Provider value={renamed}>
      <Sheet
        open={props.part !== null}
        onClose={({ reason }) => {
          if (untracked(renaming) !== null && reason === "back") backToList();
          else leave(props.onClose);
        }}
        onExited={() =>
          batch(() => {
            renaming.set(null);
            removed.set(null);
            failed.set(false);
          })
        }
        size="full"
        scroll={false}
        padded={false}
        title={t(renaming() === null ? "appBrowserLibrary" : "appBrowserRenameBookmark")}
        leading={renaming() === null ? undefined : { id: "library-back", icon: "arrow-left", label: t("back"), onPress: backToList }}
        trailing={
          renaming() === null && pages().length > 0
            ? [
                {
                  id: "library-clear",
                  icon: "trash-2",
                  label: t(part() === "bookmarks" ? "appBrowserClearBookmarks" : "appBrowserClearHistory"),
                  onPress: () => void clear(),
                },
              ]
            : undefined
        }
        pinned={
          renaming() === null ? (
            <View class="gap-2">
              <Segmented
                options={[
                  { key: "bookmarks", label: t("appBrowserBookmarks") },
                  { key: "history", label: t("mobileSectionHistory") },
                ]}
                selected={part()}
                onSelect={(key) =>
                  batch(() => {
                    props.onPart(key);
                    removed.set(null);
                    failed.set(false);
                  })
                }
                accessibilityLabel={t("appBrowserLibrary")}
              />
              <If when={failed()}>
                <Text variant="meta" tone="destructive">
                  {t("appSaveFailed")}
                </Text>
              </If>
            </View>
          ) : undefined
        }
        footer={
          renaming() !== null ? (
            <Button block label={t("queueSaveAction")} disabled={name().trim() === ""} onPress={save} testID="library-rename-save" />
          ) : (
            <If when={removed()}>{(last) => <UndoBar name={nameOf(last().page)} onUndo={() => restore(last())} />}</If>
          )
        }
        testID="library-sheet"
      >
        <View class="min-h-0 flex-1">
          <View class="min-h-0 flex-1" accessibilityElementsHidden={renaming() !== null}>
            <PageList
              part={part()}
              pages={pages()}
              bottom={removed() === null ? safeArea().bottom + 16 : 16}
              onOpen={open}
              onRename={rename}
              onRemove={remove}
            />
          </View>
          {/* 盖在列表上面，返回时滚动位置还在。 */}
          <If when={renaming()}>
            {(page) => (
              <View class="absolute inset-0 bg-raised px-4">
                <Field
                  label={t("taskInfoColumnName")}
                  hint={shortUrl(page().url)}
                  value={name()}
                  onChange={(value) => name.set(value)}
                  maxLength={MAX_TITLE}
                  clearable
                  autoFocus
                  selectOnFocus
                  returnKey="done"
                  onSubmit={save}
                  testID="library-rename-name"
                />
              </View>
            )}
          </If>
        </View>
      </Sheet>
    </SheetAsks.Provider>
  );
}

type Entry = { key: string; day: number; page: null } | { key: string; day: null; page: SavedPage };

function PageList(props: {
  part: LibraryPart;
  pages: readonly SavedPage[];
  bottom: number;
  onOpen: (page: SavedPage) => void;
  onRename: (page: SavedPage) => void;
  onRemove: (page: SavedPage) => void;
}): JSX.Element {
  const entries = computed(() => (props.part === "bookmarks" ? props.pages.map(entryOf) : byDay(props.pages)));
  return (
    <List
      class="min-h-0 flex-1"
      each={entries()}
      keyExtractor={(entry) => entry.key}
      estimatedItemSize={56}
      keyboardShouldPersistTaps="handled"
      contentStyle={{ paddingBottom: props.bottom }}
      empty={
        <EmptyState
          icon={props.part === "bookmarks" ? "bookmark" : "history"}
          title={t(props.part === "bookmarks" ? "appBrowserNoBookmarks" : "appBrowserNoHistory")}
          message={t(props.part === "bookmarks" ? "appBrowserNoBookmarksMessage" : "appBrowserNoHistoryMessage")}
        />
      }
      testID="library-list"
    >
      {(entry) => (
        <If
          when={entry().page}
          else={
            <View class="px-4 pb-1 pt-4">
              <Text variant="meta" weight="strong" header>
                {dayLabel(entry().day ?? 0)}
              </Text>
            </View>
          }
        >
          {(page) => (
            <ResultRow
              title={nameOf(page())}
              query=""
              leading={<SiteMark url={page().url} size="row" />}
              detail={shortUrl(page().url)}
              margin="container"
              onPress={() => props.onOpen(page())}
              trailing={
                <If
                  when={props.part === "bookmarks"}
                  else={
                    <IconButton
                      icon="x"
                      tone="muted"
                      label={t("appBrowserForgetVisit", { name: nameOf(page()) })}
                      onPress={() => props.onRemove(page())}
                    />
                  }
                >
                  <ActionMenu
                    title={nameOf(page())}
                    items={[
                      { id: "rename", label: t("renameTask"), icon: "pencil", onSelect: () => props.onRename(page()) },
                      { id: "delete", label: t("delete"), icon: "trash-2", destructive: true, onSelect: () => props.onRemove(page()) },
                    ]}
                    trigger={
                      <IconButton icon="ellipsis-vertical" tone="muted" label={t("appBrowserPageMore", { name: nameOf(page()) })} />
                    }
                  />
                </If>
              }
              testID={`library:${page().url}`}
            />
          )}
        </If>
      )}
    </List>
  );
}

const entryOf = (page: SavedPage): Entry => ({ key: page.url, day: null, page });

const dayOf = (time: number): number => new Date(time).setHours(0, 0, 0, 0);

/** 按访问的日子分组。先按时刻排序：手机时间改动过时，同一天才不会分成两组。 */
function byDay(pages: readonly SavedPage[]): Entry[] {
  const entries: Entry[] = [];
  let last: number | null = null;
  for (const page of pages.toSorted((left, right) => right.at - left.at)) {
    const day = dayOf(page.at);
    if (day !== last) entries.push({ key: `day:${day}`, day, page: null });
    last = day;
    entries.push(entryOf(page));
  }
  return entries;
}

function dayLabel(day: number): string {
  const today = dayOf(Date.now());
  if (day === today) return t("today");
  // 往前一毫秒就是昨天；不减 24 小时，换夏令时的那天不是 24 小时。
  return day === dayOf(today - 1) ? t("yesterday") : fmt.date(day / 1000);
}

/** 停在面板底部，直到做了别的事：不计时，来得及读完再按。 */
function UndoBar(props: { name: string; onUndo: () => void }): JSX.Element {
  return (
    <View class="min-h-12 flex-row items-center gap-3" accessibilityLiveRegion="polite">
      <Text class="min-w-0 flex-1" lines={2}>
        {t("appBrowserBookmarkRemoved", { name: props.name })}
      </Text>
      <Button variant="ghost" size="sm" label={t("mobileGeneralUndo")} onPress={() => props.onUndo()} testID="library-undo" />
    </View>
  );
}
