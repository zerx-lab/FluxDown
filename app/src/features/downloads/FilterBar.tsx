// 筛选条（DESIGN §4.2）：状态、「筛选」按钮，以及已生效的条件。它和传输面板同属列表头，一起滚动。
import type { JSX } from "nsh";
import { Scroll, View } from "nsh";
import { t } from "../../i18n";
import type { DownloadStatusFilter } from "../../shared/downloads";
import { router } from "../../shell";
import { downloads } from "../../store";
import { Chip, PAGE_MARGIN } from "../../ui";
import { conditions, statusBarShown, statusLabel, statusOptions } from "./filters";

/** 需要留意数量的状态才写数量。 */
const COUNTED: Partial<Record<DownloadStatusFilter, true>> = { incomplete: true, failed: true, paused: true, seeding: true };

const countOf = (status: DownloadStatusFilter): number | undefined =>
  COUNTED[status] ? downloads.count(status) || undefined : undefined;

export function FilterBar(): JSX.Element {
  const selected = () => downloads.filters().status;
  return (
    <View class="gap-1 pb-1 pt-3">
      <View class="flex-row items-center">
        <If when={statusBarShown()}>
          <Scroll horizontal scrollbar={false} class="min-w-0 flex-1" fadingEdgeLength={{ end: 16 }} testID="status-bar">
            <View class="flex-row items-center gap-2 py-1.5 pl-4 pr-4 @[600px]:pl-6">
              <Each of={statusOptions()} key={(status) => status}>
                {(status) => (
                  <Chip
                    label={statusLabel(status())}
                    count={countOf(status())}
                    selected={selected() === status()}
                    onPress={() => downloads.setFilters({ status: status() })}
                    testID={`status-${status()}`}
                  />
                )}
              </Each>
            </View>
          </Scroll>
        </If>
        {/* 不随状态一起横向滚动，窄屏上也一直够得着。 */}
        <View class={`shrink-0 py-1.5 pr-4 @[600px]:pr-6 ${statusBarShown() ? "pl-2" : "pl-4 @[600px]:pl-6"}`}>
          <Chip
            icon="sliders-horizontal"
            label={t("appFilter")}
            onPress={() => router.present({ name: "downloadFilters" })}
            testID="open-filters"
          />
        </View>
      </View>
      <If when={conditions().length > 0}>
        <View class={`flex-row flex-wrap gap-2 pb-1 ${PAGE_MARGIN}`}>
          <Each of={conditions()} key={(condition) => condition.key}>
            {(condition) => (
              <Chip
                label={condition().label}
                selected
                removeLabel={t("appRemoveFilter", { name: condition().label })}
                onRemove={() => downloads.setFilters({ [condition().key]: null })}
                testID={`condition-${condition().key}`}
              />
            )}
          </Each>
        </View>
      </If>
    </View>
  );
}
