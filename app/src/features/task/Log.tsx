// 日志。详情里只放最近几条；全部日志另开一页，只创建看得见的行，停在末尾时跟随新记录，往上翻时停在原处。
import type { JSX, ListRef } from "nsh";
import { computed, List, signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import type { TaskActivityDto } from "../../shared/protocol";
import { HostBanner, HostScoped, reasonOf, router, toast, usePageHost, usePageState } from "../../shell";
import { Banner, Button, EmptyState, Page, PAGE_COLUMN, PAGE_MARGIN, Section, Skeleton, Spinner, Text, usePageScroll } from "../../ui";
import { copyText } from "./fields";
import { clockText, dayNumber, dayText, describeEntry } from "./logText";
import { type Activity, useActivity } from "./useActivity";
import { useLeaveWhenGone } from "./useLeaveWhenGone";

const PREVIEW = 8;
/** 离末尾这么近就算停在末尾。 */
const END_SLACK = 40;

interface Line {
  entry: TaskActivityDto;
  /** 与上一条不在同一天，先写日期。 */
  newDay: boolean;
}

function withDays(entries: readonly TaskActivityDto[]): Line[] {
  const zoneOffsetMs = new Date().getTimezoneOffset() * 60_000;
  let before = Number.NaN;
  return entries.map((entry) => {
    const day = dayNumber(entry.timestampMs, zoneOffsetMs);
    const line = { entry, newDay: day !== before };
    before = day;
    return line;
  });
}

function LogLineRow(props: { line: Line }): JSX.Element {
  const line = computed(() => describeEntry(props.line.entry));
  return (
    <View class="gap-1 py-1.5">
      <If when={props.line.newDay}>
        <View class="pt-1">
          <Text variant="meta" tone="muted" weight="medium" header numeric>
            {dayText(props.line.entry.timestampMs)}
          </Text>
        </View>
      </If>
      <View class="flex-row gap-3">
        <Text variant="meta" tone="muted" numeric>
          {clockText(props.line.entry.timestampMs)}
        </Text>
        <View class="min-w-0 flex-1">
          <Text variant="meta" tone={line().tone} selectable>
            {line().text}
          </Text>
        </View>
      </View>
    </View>
  );
}

/** 没有记录可看时：正在取、没取到、确实没有。 */
function LogPlaceholder(props: { activity: Activity }): JSX.Element {
  const state = props.activity.state;
  return (
    <If
      when={state().failure}
      else={
        <If
          when={state().loaded}
          else={
            <View class="gap-3 py-2" accessible accessibilityLabel={t("detailActivityLoading")}>
              <Skeleton width="70%" height={14} />
              <Skeleton width="50%" height={14} />
              <Skeleton width="60%" height={14} />
            </View>
          }
        >
          <EmptyState icon="history" title={t("detailLogEmpty")} />
        </If>
      }
    >
      {(reason) => (
        <Banner
          tone="error"
          title={t("detailActivityQueryFailed")}
          message={reason()}
          actions={[{ label: t("mobileRetry"), onPress: props.activity.retry }]}
        />
      )}
    </If>
  );
}

/** 复制全部日志，先取齐更早的页。 */
function useLogCopy(activity: Activity) {
  const host = usePageHost();
  const copying = signal(false);
  const copy = async () => {
    if (untracked(copying)) return;
    copying.set(true);
    try {
      const lines = (await activity.all()).map(
        (entry) => `${dayText(entry.timestampMs)} ${clockText(entry.timestampMs)} ${describeEntry(entry).text}`,
      );
      await copyText(lines.join("\n"));
    } catch (error) {
      toast.show({ tone: "error", text: t("appLogCopyFailed", { reason: reasonOf(error, untracked(host.name)) }) });
    } finally {
      copying.set(false);
    }
  };
  return { copying, copy };
}

export function LogSection(props: { taskId: string }): JSX.Element {
  const activity = useActivity(() => props.taskId);
  const { copying, copy } = useLogCopy(activity);
  const recent = computed(() => withDays(activity.entries().slice(-PREVIEW)));
  const more = () => activity.entries().length > PREVIEW || activity.state().hasOlder;
  return (
    <If when={recent().length > 0} else={<LogPlaceholder activity={activity} />}>
      <Section
        title={t("appLogRecent")}
        action={
          <View class="flex-row flex-wrap justify-end">
            <Button
              variant="ghost"
              size="sm"
              icon="copy"
              label={t("appLogCopy")}
              busy={copying()}
              onPress={() => void copy()}
              testID="task-log-copy"
            />
            <If when={more()}>
              <Button
                variant="ghost"
                size="sm"
                label={t("appLogAll")}
                onPress={() => router.push({ name: "taskLog", taskId: props.taskId })}
                testID="task-log-all"
              />
            </If>
          </View>
        }
        testID="task-log"
      >
        <View class="px-4 py-2">
          <Each of={recent()} key={(line) => String(line.entry.id)}>
            {(line) => <LogLineRow line={line()} />}
          </Each>
        </View>
      </Section>
    </If>
  );
}

export function LogPage(props: { params: { taskId: string } }): JSX.Element {
  useLeaveWhenGone(() => props.params.taskId, true);
  return <HostScoped>{() => <FullLog taskId={props.params.taskId} />}</HostScoped>;
}

function FullLog(props: { taskId: string }): JSX.Element {
  const activity = useActivity(() => props.taskId);
  const { copying, copy } = useLogCopy(activity);
  return (
    <Page
      variant="pushed"
      title={t("detailTabLog")}
      scroll={false}
      banner={<HostBanner />}
      actions={
        activity.state().loaded && activity.entries().length > 0
          ? [{ id: "log-copy", icon: "copy", label: t("appLogCopy"), busy: copying(), onPress: () => void copy() }]
          : undefined
      }
    >
      <LogList activity={activity} />
    </Page>
  );
}

function LogList(props: { activity: Activity }): JSX.Element {
  // 转屏后重建：原来跟着末尾的仍在末尾，往上翻过的回到原来的那一行。
  const atEnd = usePageState("atEnd", () => true);
  const opensAtEnd = untracked(atEnd);
  const lines = computed(() => withDays(props.activity.entries()));
  const page = usePageScroll(lines, (line) => String(line.entry.id), { restore: !opensAtEnd });
  const state = props.activity.state;
  const list = signal<ListRef | null>(null);
  return (
    <View class="min-h-0 flex-1">
      <List
        {...page.list}
        ref={(node) => {
          list.set(node);
          page.list.ref(node);
        }}
        contentOffset={opensAtEnd ? undefined : page.list.contentOffset}
        initialScrollAtEnd={opensAtEnd}
        maintainVisibleContentPosition={{ autoscrollToBottomThreshold: END_SLACK }}
        class="flex-1"
        estimatedItemSize={36}
        onLoadMoreAtStart={props.activity.loadOlder}
        onScroll={({ offset, size, contentSize }) => atEnd.set(offset.y + size.height >= contentSize.height - END_SLACK)}
        testID="log-list"
        header={
          <>
            {page.header()}
            <View class={`pt-2 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
              <If when={lines().length > 0} else={<LogPlaceholder activity={props.activity} />}>
                <If
                  when={state().failure}
                  else={
                    <If when={state().hasOlder}>
                      <View class="items-center py-2">
                        <Spinner size={20} accessibilityLabel={t("detailActivityLoading")} />
                      </View>
                    </If>
                  }
                >
                  {(reason) => (
                    <Banner
                      tone="error"
                      title={t("detailActivityQueryFailed")}
                      message={reason()}
                      actions={[
                        {
                          label: t("mobileRetry"),
                          onPress: () => (state().hasOlder ? props.activity.loadOlder() : props.activity.retry()),
                        },
                      ]}
                    />
                  )}
                </If>
                <If when={!state().hasOlder && state().truncated}>
                  <Text variant="meta" tone="muted">
                    {t("detailActivityTruncated")}
                  </Text>
                </If>
              </If>
            </View>
          </>
        }
      >
        {(line) => (
          <View class={`${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <LogLineRow line={line()} />
          </View>
        )}
      </List>
      <If when={!atEnd() && lines().length > 0}>
        <View class="absolute left-0 right-0 items-center" style={{ bottom: page.bottomInset(), pointerEvents: "box-none" }}>
          <Button
            variant="secondary"
            size="sm"
            icon="arrow-down"
            label={t("assistantScrollToBottom")}
            onPress={() => list()?.scrollToEnd({ animated: true })}
            testID="log-to-end"
          />
        </View>
      </If>
    </View>
  );
}
