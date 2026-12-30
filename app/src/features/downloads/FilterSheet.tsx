// 筛选与排序面板：改动立即作用于后面的列表，关掉就能看到结果。
import type { JSX } from "nsh";
import { View } from "nsh";
import { t } from "../../i18n";
import type { SheetControl } from "../../shell";
import type { NoParams } from "../../shell/routes";
import type { DownloadGroupBy, DownloadOrder, DownloadSortKey } from "../../store";
import { downloads, GROUP_BY_OPTIONS, SORT_KEY_OPTIONS } from "../../store";
import { Chip, Section, Segmented, Sheet } from "../../ui";
import {
  categoryOptions,
  clearConditions,
  conditions,
  deviceOptions,
  type Option,
  queueOptions,
  statusBarShown,
  statusLabel,
  tagOptions,
} from "./filters";
import { OPEN_STATUSES, openStatus, setOpenStatus } from "./openStatus";

declare module "../../shell/routes" {
  interface Sheets {
    downloadFilters: NoParams;
  }
}

const SORT_LABELS: Record<DownloadSortKey, () => string> = {
  completed_at: () => t("downloadSortCompletedAt"),
  created: () => t("viewSortCreated"),
  name: () => t("viewSortName"),
  size: () => t("viewSortSize"),
};

/** 方向按所选的键说人话，不写升序、降序。 */
const DIRECTION_LABELS: Record<DownloadSortKey, () => { desc: string; asc: string }> = {
  completed_at: () => ({ desc: t("appSortNewest"), asc: t("appSortOldest") }),
  created: () => ({ desc: t("appSortNewest"), asc: t("appSortOldest") }),
  name: () => ({ desc: t("appSortZA"), asc: t("appSortAZ") }),
  size: () => ({ desc: t("appSortLargest"), asc: t("appSortSmallest") }),
};

const GROUP_LABELS: Record<DownloadGroupBy, () => string> = {
  date: () => t("viewGroupDate"),
  none: () => t("viewGroupNone"),
  status: () => t("viewGroupStatus"),
  type: () => t("viewGroupType"),
  queue: () => t("viewGroupQueue"),
  site: () => t("viewGroupSite"),
};

const sortOptions = (): Option[] => SORT_KEY_OPTIONS.map((id) => ({ id, label: SORT_LABELS[id]() }));
const groupOptions = (): Option[] => GROUP_BY_OPTIONS.map((id) => ({ id, label: GROUP_LABELS[id]() }));

export function FilterSheet(props: { params: NoParams; sheet: SheetControl }): JSX.Element {
  const filters = () => downloads.filters();
  const order = () => downloads.order();
  // 要扫全表，打开时取一次。
  const tags = tagOptions();
  const direction = () => {
    const { desc, asc } = DIRECTION_LABELS[order().sortKey]();
    return order().sortKey === "name"
      ? [{ key: "asc" as const, label: asc }, { key: "desc" as const, label: desc }]
      : [{ key: "desc" as const, label: desc }, { key: "asc" as const, label: asc }];
  };
  // 换排序键时回到这个键最常用的方向：名称从 A 开始，其余最近、最大的在前。
  const sortBy = (sortKey: DownloadSortKey) => {
    if (sortKey === order().sortKey) return;
    const sortDir: DownloadOrder["sortDir"] = sortKey === "name" ? "asc" : "desc";
    downloads.setOrder({ sortKey, sortDir });
  };
  return (
    <Sheet
      {...props.sheet}
      title={t("appFilterTitle")}
      trailing={conditions().length > 0 ? [{ id: "clear-conditions", label: t("appClearFilters"), onPress: clearConditions }] : undefined}
      testID="filter-sheet"
    >
      <Choices
        title={t("saveDirCategory")}
        options={categoryOptions()}
        selected={filters().category}
        onSelect={(category) => downloads.setFilters({ category })}
        id="category"
      />
      <Choices
        title={t("setShowSidebarQueues")}
        options={queueOptions()}
        selected={filters().queueId}
        onSelect={(queueId) => downloads.setFilters({ queueId })}
        id="queue"
      />
      <Choices
        title={t("taskEditTags")}
        options={tags}
        selected={filters().tag}
        onSelect={(tag) => downloads.setFilters({ tag })}
        id="tag"
      />
      <Choices
        title={t("deviceSection")}
        options={deviceOptions()}
        selected={filters().deviceId}
        onSelect={(deviceId) => downloads.setFilters({ deviceId })}
        id="device"
      />
      <Section title={t("viewSectionSort")} plain>
        <Chips options={sortOptions()} selected={order().sortKey} onPress={(id) => sortBy(id as DownloadSortKey)} id="sort" />
        <Segmented
          options={direction()}
          selected={order().sortDir}
          onSelect={(sortDir) => downloads.setOrder({ sortDir })}
          accessibilityLabel={t("viewSectionSort")}
        />
      </Section>
      <Section title={t("viewSectionGroupBy")} plain>
        <Chips
          options={groupOptions()}
          selected={order().groupBy}
          onPress={(id) => downloads.setOrder({ groupBy: id as DownloadGroupBy })}
          id="group"
        />
      </Section>
      <If when={statusBarShown()}>
        <Section title={t("appOpenWith")} plain>
          <Chips
            options={OPEN_STATUSES.map((id) => ({ id, label: statusLabel(id) }))}
            selected={openStatus()}
            onPress={(id) => void setOpenStatus(id as (typeof OPEN_STATUSES)[number])}
            id="open"
          />
        </Section>
      </If>
    </Sheet>
  );
}

function Chips(props: {
  id: string;
  options: readonly Option[];
  selected: string | null;
  onPress: (id: string) => void;
}): JSX.Element {
  return (
    <View class="flex-row flex-wrap gap-2">
      <Each of={props.options} key={(option) => option.id}>
        {(option) => (
          <Chip
            label={option().label}
            selected={props.selected === option().id}
            onPress={() => props.onPress(option().id)}
            testID={`${props.id}-${option().id}`}
          />
        )}
      </Each>
    </View>
  );
}

/** 一组可以不选的条件，再点一次取消；只有一个选项时没有可筛的，不显示。 */
function Choices(props: {
  id: string;
  title: string;
  options: readonly Option[];
  selected: string | null;
  onSelect: (id: string | null) => void;
}): JSX.Element {
  return (
    <If when={props.options.length > 1 || props.selected !== null}>
      <Section title={props.title} plain>
        <Chips
          id={props.id}
          options={props.options}
          selected={props.selected}
          onPress={(id) => props.onSelect(id === props.selected ? null : id)}
        />
      </Section>
    </If>
  );
}
