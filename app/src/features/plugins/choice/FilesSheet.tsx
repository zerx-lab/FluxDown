// 一个链接解析出的文件清单：逐级进目录、按类型筛选、搜索、全选，挑好后建任务组。勾选与命名规则同 Web。
// 清单里的名称来自插件，是不可信的数据。
import type { JSX } from "nsh";
import { computed, fontScale, List, Scroll, signal, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { fmt, t } from "../../../i18n";
import {
  buildManifestGroupItems,
  type ManifestDirRow,
  manifestDefaultGroupName,
  manifestExtensionLabel,
  manifestInvertVisibleSelection,
  manifestIsSearching,
  manifestItemVisible,
  type ManifestRow,
  manifestRowsAt,
  manifestSelectAllVisible,
  manifestSelectionStat,
  type ManifestSortKey,
  manifestSourceHost,
  manifestToggleDirSubtree,
  manifestTopExtensions,
  manifestTotalSize,
  manifestUpPath,
} from "../../../shared/links";
import type { PreviewItemDto, ResolvePreviewResponse } from "../../../shared/protocol";
import { type FilePickerProps, useUnsaved } from "../../../shell";
import {
  ActionMenu,
  Button,
  Checkbox,
  Chip,
  EmptyState,
  FileIcon,
  FooterNote,
  hairline,
  Icon,
  IconButton,
  isLandscape,
  isLargeText,
  SearchField,
  Sheet,
  SheetAsks,
  Text,
} from "../../../ui";
import { oneLine } from "../view/text";

/** 左侧勾选区宽度。 */
const GUTTER = 56;
/** 行高固定：一行名称加一行大小，随系统字号变化。 */
const rowHeight = (): number => Math.round(20 + 42 * fontScale());
const UNSELECTED = new Set<string>();

export function FilesSheet(props: FilePickerProps & { preview: ResolvePreviewResponse; sourceUrl: string }): JSX.Element {
  const { preview, sourceUrl } = props;
  const items = preview.items;
  const types = manifestTopExtensions(items);
  const cwd = signal("");
  const search = signal("");
  const extFilter = signal(new Set<string>());
  const sortKey = signal<ManifestSortKey>("name");
  // 插件给出的文件默认都要（插件文档如此约定，与 PC 相同）。
  const selected = signal(new Set(items.map((item) => item.id)));
  // 默认全选，少了哪个就是用户挑过的；正在建任务时由建任务那一步说结果。
  const picked = () => !props.busy && selected().size !== items.length;
  const leave = useUnsaved(picked, () => t("manifestDialogTitle"));

  const searching = () => manifestIsSearching(search());
  const visible = computed(() => {
    const filter = { extFilter: extFilter(), search: search() };
    return items.filter((item) => manifestItemVisible(item, filter));
  });
  // 勾选不改行与次序，每次打勾不用重建目录树。
  const layout = computed(() =>
    manifestRowsAt({ items, cwd: cwd(), selectedItemIds: UNSELECTED, extFilter: extFilter(), search: search(), sortKey: sortKey() }),
  );
  const shownChecked = computed(() => visible().reduce((count, item) => count + Number(selected().has(item.id)), 0));
  /** 每个目录（含下级）里勾选了几个看得见的文件。 */
  const checkedIn = computed(() => {
    const counts = new Map<string, number>();
    const chosen = selected();
    for (const { id, path } of visible()) {
      if (!chosen.has(id) || path === "") continue;
      for (let end = path.indexOf("/"); end >= 0; end = path.indexOf("/", end + 1)) {
        const dir = path.slice(0, end);
        counts.set(dir, (counts.get(dir) ?? 0) + 1);
      }
      counts.set(path, (counts.get(path) ?? 0) + 1);
    }
    return counts;
  });
  const stat = computed(() => manifestSelectionStat(items, selected()));

  const up = () => cwd.set(manifestUpPath({ items, cwd: layout().cwd, extFilter: extFilter() }));
  const showType = (next: Set<string>) => {
    extFilter.set(next);
    // 筛空的目录回到上层。
    cwd.set(layout().cwd);
  };
  const toggleType = (ext: string) => {
    const next = new Set(extFilter());
    if (!next.delete(ext)) next.add(ext);
    showType(next);
  };
  const toggleFile = (id: string) => {
    if (props.busy) return;
    const next = new Set(selected());
    if (!next.delete(id)) next.add(id);
    selected.set(next);
  };
  const toggleDir = (dirPath: string) =>
    selected.set(manifestToggleDirSubtree({ items, dirPath, selectedItemIds: selected(), extFilter: extFilter(), search: "" }));
  const scopeState = () => (shownChecked() === 0 ? false : shownChecked() === visible().length ? true : "mixed");
  const toggleScope = () => {
    if (scopeState() === true) {
      const shown = new Set(visible().map((item) => item.id));
      selected.set(new Set([...selected()].filter((id) => !shown.has(id))));
    } else selected.set(manifestSelectAllVisible(items, { extFilter: extFilter(), search: search() }));
  };
  const clearFilter = () => {
    search.set("");
    showType(new Set());
  };

  const scope = () =>
    searching() || extFilter().size > 0
      ? t("appBtScopeMatches", { n: visible().length })
      : t("appBtScopeAll", { n: items.length, size: fmt.bytes(manifestTotalSize(items)) });
  /** 所在目录；搜索时是结果数。 */
  const place = () => {
    if (searching()) return t("manifestSearchResultCount", { count: visible().length });
    return oneLine(layout().cwd.split("/").join(" / "));
  };
  const confirm = (later: boolean) => {
    if (props.busy || props.blocked !== null || selected().size === 0) return;
    props.onConfirm(
      {
        items: buildManifestGroupItems(items, selected()),
        groupName: manifestDefaultGroupName(preview.name, sourceUrl) || undefined,
        resolverPluginId: preview.pluginId || undefined,
        archiveMetadata: preview.archiveMetadata,
      },
      later,
    );
  };
  const label = () => {
    const { count, size } = stat();
    if (count === 0) return t("manifestNoSelection");
    if (props.scheduled) return t("appNewStartScheduled");
    return size > 0 ? t("btFileSelectConfirm", { count, size: fmt.bytes(size) }) : t("appNewStartMany", { n: count });
  };
  const note = () => {
    if (props.blocked !== null) return props.blocked;
    const unknown = stat().unknownCount;
    return [
      props.ignored === "" ? "" : t("appPluginFilesIgnored", { names: props.ignored }),
      unknown === 0 ? "" : t("manifestUnknownSizeNote", { count: unknown }),
    ]
      .filter(Boolean)
      .join("\n");
  };
  const stacked = () => isLargeText() || isLandscape();
  const later = () => (
    <If when={!props.scheduled}>
      <Button
        variant="secondary"
        label={t("changelogLater")}
        accessibilityHint={t("appNewLaterHint")}
        disabled={props.busy || props.blocked !== null || selected().size === 0}
        onPress={() => confirm(true)}
        testID="files-later"
      />
    </If>
  );

  return (
    <SheetAsks.Provider value={picked}>
      <Sheet
        open={props.open}
        onClose={({ reason }) => {
          if (reason === "back" && !searching() && layout().cwd !== "") up();
          else leave(props.onClose);
        }}
        onExited={props.onExited}
        size="full"
        scroll={false}
        padded={false}
        dismissible={!props.busy}
        title={t("manifestDialogTitle")}
        description={[t("manifestSummary", { count: items.length, size: fmt.bytes(manifestTotalSize(items)) }), manifestSourceHost(sourceUrl)]
          .filter(Boolean)
          .join(" · ")}
        leading={
          searching() || layout().cwd === ""
            ? undefined
            : { id: "files-up", icon: "arrow-left", label: t("manifestBreadcrumbUpTooltip"), onPress: up }
        }
        footer={
          <>
            <If when={props.error}>{(error) => <FooterNote tone="destructive">{error()}</FooterNote>}</If>
            <If when={note()}>{(text) => <FooterNote tone="muted">{text()}</FooterNote>}</If>
            <View class={stacked() ? "gap-2" : "flex-row gap-3"}>
              <If when={!stacked()}>{later()}</If>
              <View class={stacked() ? "" : "min-w-0 flex-1"}>
                <Button
                  block
                  label={label()}
                  busy={props.busy}
                  disabled={props.blocked !== null || selected().size === 0}
                  onPress={() => confirm(false)}
                  testID="files-confirm"
                />
              </View>
              <If when={stacked()}>{later()}</If>
            </View>
          </>
        }
        testID="files-sheet"
      >
        <View class="min-h-0 flex-1">
          <View class="flex-row items-center gap-1 pl-4 pr-1">
            <View class="min-w-0 flex-1">
              <SearchField
                value={search()}
                onChange={(value) => search.set(value)}
                placeholder={t("manifestSearchPlaceholder")}
                testID="files-search"
              />
            </View>
            <ActionMenu
              trigger={<IconButton icon="arrow-up-down" label={t("appBtSort")} testID="files-sort" />}
              items={[
                { id: "name", label: t("manifestSortByName"), checked: sortKey() === "name", onSelect: () => sortKey.set("name") },
                { id: "size", label: t("manifestSortBySizeDesc"), checked: sortKey() === "size", onSelect: () => sortKey.set("size") },
                "divider",
                {
                  id: "invert",
                  label: t("manifestInvertSelection"),
                  onSelect: () =>
                    selected.set(manifestInvertVisibleSelection(items, selected(), { extFilter: extFilter(), search: search() })),
                },
                { id: "clear", label: t("manifestClearSelection"), onSelect: () => selected.set(new Set()) },
              ]}
            />
          </View>
          <If when={types.length > 1}>
            <Scroll horizontal scrollbar={false} keyboardShouldPersistTaps="handled">
              <View class="flex-row gap-2 px-4 py-2">
                <Chip label={t("btFileFilterAll")} selected={extFilter().size === 0} onPress={() => showType(new Set())} />
                <Each of={types} key={(type) => type.ext}>
                  {(type) => (
                    <Chip
                      label={type().ext === manifestExtensionLabel("") ? t("manifestNoExtension") : type().ext}
                      count={type().count}
                      selected={extFilter().has(type().ext)}
                      onPress={() => toggleType(type().ext)}
                      testID={`files-type-${type().ext}`}
                    />
                  )}
                </Each>
              </View>
            </Scroll>
          </If>
          <View class="border-border px-4" style={{ borderBottomWidth: hairline() }}>
            <Checkbox
              checked={scopeState()}
              label={scope()}
              disabled={props.busy || visible().length === 0}
              onChange={toggleScope}
              testID="files-scope"
            />
            <If when={place()}>
              {(text) => (
                <View class="pb-2">
                  <Text variant="meta" tone="muted" lines={1} ellipsis="middle">
                    {text()}
                  </Text>
                </View>
              )}
            </If>
          </View>
          <List
            class="min-h-0 flex-1"
            each={layout().rows}
            keyExtractor={(row) => (row.kind === "dir" ? `d/${row.row.path}` : `f/${row.row.item.id}`)}
            estimatedItemSize={rowHeight()}
            keyboardDismissMode="on-drag"
            keyboardShouldPersistTaps="handled"
            testID="files-list"
            empty={
              <EmptyState icon="search" title={t("manifestTreeEmpty")} actions={[{ label: t("appBtClearFilter"), onPress: clearFilter }]} />
            }
          >
            {(row) => (
              <Entry
                row={row()}
                busy={props.busy}
                checked={(id) => selected().has(id)}
                checkedIn={(path) => checkedIn().get(path) ?? 0}
                onFile={toggleFile}
                onDir={toggleDir}
                onEnter={(path) => cwd.set(path)}
              />
            )}
          </List>
        </View>
      </Sheet>
    </SheetAsks.Provider>
  );
}

interface EntryProps {
  row: ManifestRow;
  busy: boolean;
  checked: (id: string) => boolean;
  checkedIn: (path: string) => number;
  onFile: (id: string) => void;
  onDir: (path: string) => void;
  onEnter: (path: string) => void;
}

function Entry(props: EntryProps): JSX.Element {
  const dir = (): ManifestDirRow | null => (props.row.kind === "dir" ? props.row.row : null);
  const file = (): PreviewItemDto | null => (props.row.kind === "file" ? props.row.row.item : null);
  const name = () => {
    const folder = dir();
    if (folder !== null) return oneLine(folder.labels.join(" / "));
    const item = file()!;
    return oneLine(item.name) || item.id;
  };
  const detail = () => {
    const folder = dir();
    if (folder !== null) {
      const size = folder.unknown ? t("manifestDirSizeUnknown") : fmt.bytes(folder.size);
      return `${t("manifestItemsCount", { count: folder.count })} · ${size}`;
    }
    const item = file()!;
    const size = item.size > 0 ? fmt.bytes(item.size) : t("manifestFileSizeUnknown");
    // 搜索结果混着各级目录，写明在哪里。
    return props.row.kind === "file" && props.row.row.showPath && item.path !== "" ? `${oneLine(item.path)} · ${size}` : size;
  };
  const checked = () => {
    const folder = dir();
    if (folder === null) return props.checked(file()!.id);
    const count = props.checkedIn(folder.path);
    return count === 0 ? false : count === folder.count ? true : "mixed";
  };
  const toggle = () => {
    if (props.busy) return;
    const folder = dir();
    if (folder === null) props.onFile(file()!.id);
    else props.onDir(folder.path);
  };
  return (
    <View class="flex-row items-center" style={{ height: rowHeight() }}>
      <View class="items-center" style={{ width: GUTTER }}>
        <Checkbox
          checked={checked()}
          accessibilityLabel={`${name()} ${detail()}`}
          disabled={props.busy}
          onChange={toggle}
          testID={`files-check-${name()}`}
        />
      </View>
      {/* 目录点开往里走；文件点哪里都是勾选，读屏与键盘用左边的勾选框。 */}
      <View
        role={dir() === null ? undefined : "button"}
        accessibilityLabel={dir() === null ? undefined : name()}
        accessibilityElementsHidden={dir() === null}
        focusable={dir() !== null}
        onPress={() => {
          const folder = dir();
          if (folder !== null) props.onEnter(folder.path);
          else {
            Haptics.selection();
            toggle();
          }
        }}
        testID={`files-row-${name()}`}
        class="min-w-0 flex-1 flex-row items-center gap-3 self-stretch pr-4 transition-colors duration-120 ease-out active:bg-muted"
      >
        <If when={dir() !== null} else={<FileIcon name={name()} size={24} />}>
          <Icon name="folder" size={24} tone="muted" />
        </If>
        <View class="min-w-0 flex-1">
          <Text lines={1} ellipsis="middle" weight={dir() === null ? undefined : "medium"}>
            {name()}
          </Text>
          <Text variant="meta" tone="muted" lines={1} ellipsis="middle" numeric>
            {detail()}
          </Text>
        </View>
        <If when={dir() !== null}>
          <Icon name="chevron-right" size={20} tone="muted" />
        </If>
      </View>
    </View>
  );
}
