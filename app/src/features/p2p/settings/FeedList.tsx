// 名单与事件共用的列表骨架：筛选、条数、加载更多、空与失败。
import type { JSX } from "nsh";
import { List, View } from "nsh";
import { t } from "../../../i18n";
import { OfflineNotice, reasonOf, usePageHost } from "../../../shell";
import type { SelectOption } from "../../../ui";
import { ActionMenu, Banner, Button, EmptyState, PAGE_COLUMN, PAGE_MARGIN, Skeleton, Text, usePageScroll } from "../../../ui";
import type { Feed } from "./feed";

export function FilterButton(props: { label: string; options: readonly SelectOption[]; value: string; onChange: (key: string) => void; testID: string }): JSX.Element {
  const label = () => props.options.find((option) => option.key === props.value)?.label ?? props.value;
  return (
    <ActionMenu
      title={props.label}
      align="start"
      trigger={<Button size="sm" variant="secondary" icon="list-filter" label={label()} testID={props.testID} />}
      items={props.options.map((option) => ({
        id: option.key,
        label: option.label,
        checked: option.key === props.value,
        onSelect: () => props.onChange(option.key),
      }))}
    />
  );
}

export interface FeedListProps<T> {
  feed: Feed<T>;
  filtered: boolean;
  emptyTitle: string;
  filters: JSX.Element;
  testID: string;
  children: (row: () => T, index: () => number) => JSX.Element;
}

export function FeedList<T extends { id: number }>(props: FeedListProps<T>): JSX.Element {
  const host = usePageHost();
  const items = () => props.feed.items() ?? [];
  const page = usePageScroll(items, (row) => String(row.id));
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={80}
      keyboardShouldPersistTaps="handled"
      testID={props.testID}
      header={
        <>
          {page.header()}
          <View class={`gap-3 pb-2 pt-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <OfflineNotice />
            {props.filters}
            <If when={props.feed.items() !== null && props.feed.error() !== null}>
              <Banner tone="warning" title={t("btGuardLoadFailed")} message={reasonOf(props.feed.error(), host.name())} />
            </If>
            <If when={items().length > 0}>
              <Text variant="meta" tone="muted" numeric>{t("btGuardEntriesTotal", { total: props.feed.total() })}</Text>
            </If>
          </View>
        </>
      }
      empty={<FeedEmpty feed={props.feed} title={props.filtered ? t("btGuardEntriesFilterEmpty") : props.emptyTitle} />}
      footer={
        <If when={props.feed.hasMore()}>
          <View class={`py-4 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <Button
              block
              variant="secondary"
              label={t("btGuardLoadMore", { shown: items().length, total: props.feed.total() })}
              busy={props.feed.loadingMore()}
              onPress={() => props.feed.more()}
              testID={`${props.testID}-more`}
            />
          </View>
        </If>
      }
    >
      {(row, index) => <View class={PAGE_COLUMN}>{props.children(row, index)}</View>}
    </List>
  );
}

function FeedEmpty<T>(props: { feed: Feed<T>; title: string }): JSX.Element {
  const host = usePageHost();
  return (
    <If
      when={props.feed.items() !== null}
      else={
        <If when={props.feed.error() !== null} else={<View class="p-4"><Skeleton height={160} /></View>}>
          <EmptyState
            icon="circle-alert"
            title={t("btGuardLoadFailed")}
            message={reasonOf(props.feed.error(), host.name())}
            actions={[{ label: t("mobileRetry"), onPress: () => props.feed.reload() }]}
          />
        </If>
      }
    >
      <EmptyState icon="shield-check" title={props.title} />
    </If>
  );
}
