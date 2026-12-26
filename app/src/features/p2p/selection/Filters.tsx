// 筛选与排序：按名称、大类、扩展名、最小体积。只影响显示，不改已经勾选的文件。
import type { JSX } from "nsh";
import { Scroll, View } from "nsh";
import { fmt, t } from "../../../i18n";
import type { BtCategory, BtSort } from "../../../shared/files";
import { type ActionEntry, ActionMenu, Chip, IconButton, SearchField } from "../../../ui";
import type { BtPicker } from "./picker";

const CATEGORY = {
  video: "btFileFilterVideo",
  subtitle: "btFileFilterSubtitle",
  audio: "btFileFilterAudio",
  image: "btFileFilterImage",
  other: "btFileFilterOther",
} as const satisfies Record<Exclude<BtCategory, "all">, string>;

const MIB = 1024 * 1024;
const MIN_SIZES = [10 * MIB, 100 * MIB, 1024 * MIB];
/** 菜单只列最常见的扩展名，其余用名称搜索。 */
const MAX_EXTENSIONS = 10;

export function Filters(props: { picker: BtPicker }): JSX.Element {
  const { picker } = props;
  const minSizeText = (bytes: number) => t("appBtMinSize", { size: fmt.bytes(bytes) });
  const conditions = (): ActionEntry[] => {
    const { extension, minSize } = picker.filter();
    const formats = picker.tree.extensions.slice(0, MAX_EXTENSIONS).map(
      ({ name, count }): ActionEntry => ({
        id: `ext-${name}`,
        label: `.${name}`,
        detail: t("appBtFileCount", { n: count }),
        checked: extension === name,
        onSelect: () => picker.setFilter({ extension: extension === name ? "" : name }),
      }),
    );
    const sizes = MIN_SIZES.map(
      (bytes): ActionEntry => ({
        id: `size-${bytes}`,
        label: minSizeText(bytes),
        checked: minSize === bytes,
        onSelect: () => picker.setFilter({ minSize: minSize === bytes ? 0 : bytes }),
      }),
    );
    return formats.length === 0 ? sizes : [...formats, "divider", ...sizes];
  };
  const category = () => picker.filter().category;

  return (
    <View class="gap-2 pb-2">
      <View class="flex-row items-center gap-1 pl-4 pr-1">
        <View class="min-w-0 flex-1">
          <SearchField
            value={picker.filter().query}
            onChange={(query) => picker.setFilter({ query })}
            placeholder={t("btFileSearchPlaceholder")}
            testID="bt-search"
          />
        </View>
        <ActionMenu trigger={<IconButton icon="sliders-horizontal" label={t("appBtConditions")} testID="bt-conditions" />} items={conditions()} />
      </View>
      <If when={picker.tree.categories.length > 1 || picker.filter().extension !== "" || picker.filter().minSize > 0}>
        <Scroll horizontal scrollbar={false} keyboardShouldPersistTaps="handled">
          <View class="flex-row gap-2 px-4 py-1">
            <If when={picker.filter().extension}>
              {(extension) => (
                <Chip
                  label={`.${extension()}`}
                  selected
                  onRemove={() => picker.setFilter({ extension: "" })}
                  removeLabel={t("appBtRemoveCondition", { name: `.${extension()}` })}
                />
              )}
            </If>
            <If when={picker.filter().minSize}>
              {(bytes) => (
                <Chip
                  label={minSizeText(bytes())}
                  selected
                  onRemove={() => picker.setFilter({ minSize: 0 })}
                  removeLabel={t("appBtRemoveCondition", { name: minSizeText(bytes()) })}
                />
              )}
            </If>
            <If when={picker.tree.categories.length > 1}>
              <Chip label={t("btFileFilterAll")} selected={category() === "all"} onPress={() => picker.setFilter({ category: "all" })} />
              <Each of={picker.tree.categories} key={({ id }) => id}>
                {(item) => (
                  <Chip
                    label={t(CATEGORY[item().id])}
                    count={item().count}
                    selected={category() === item().id}
                    onPress={() => picker.setFilter({ category: category() === item().id ? "all" : item().id })}
                    testID={`bt-category-${item().id}`}
                  />
                )}
              </Each>
            </If>
          </View>
        </Scroll>
      </If>
    </View>
  );
}

const SORTS = [
  { id: "original", label: "btFileSortOriginal", sort: { column: "name", direction: "original" } },
  { id: "nameAscending", label: "appBtSortNameAsc", sort: { column: "name", direction: "ascending" } },
  { id: "nameDescending", label: "appBtSortNameDesc", sort: { column: "name", direction: "descending" } },
  { id: "sizeDescending", label: "appBtSortLargest", sort: { column: "size", direction: "descending" } },
  { id: "sizeAscending", label: "appBtSortSmallest", sort: { column: "size", direction: "ascending" } },
] as const satisfies readonly { id: string; label: string; sort: BtSort }[];

export function SortMenu(props: { picker: BtPicker }): JSX.Element {
  const { picker } = props;
  const items = (): ActionEntry[] => {
    const current = picker.sort();
    const sorts = SORTS.map(
      ({ id, label, sort }): ActionEntry => ({
        id,
        label: t(label),
        checked: sort.direction === current.direction && (sort.direction === "original" || sort.column === current.column),
        onSelect: () => picker.setSort(sort),
      }),
    );
    if (!picker.hasFolders || picker.filtering()) return sorts;
    return [
      ...sorts,
      "divider",
      { id: "expand", label: t("appBtExpandAll"), icon: "chevron-down", onSelect: () => picker.collapseAll(false) },
      { id: "collapse", label: t("appBtCollapseAll"), icon: "chevron-right", onSelect: () => picker.collapseAll(true) },
    ];
  };
  return <ActionMenu trigger={<IconButton icon="arrow-up-down" label={t("appBtSort")} testID="bt-sort" />} items={items()} />;
}
