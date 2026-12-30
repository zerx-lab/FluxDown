// 管理订阅源：每个源的更新状态与失败原因，拖动调整顺序。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { t, translate } from "../../i18n";
import type { RssSourceDto } from "../../shared/protocol";
import { sourceDisplayName, sourceStatusLine } from "../../shared/rss";
import { OfflineNotice, router, usePageHost } from "../../shell";
import { daemonField, session } from "../../store";
import { EmptyState, Page, ReorderList, Row, Section, Skeleton, StatusDot } from "../../ui";
import { isRefreshing, refreshSources, reorderSources } from "./actions";
import { clock } from "./clock";
import { rssSources } from "./feed";

/** 主机接受新顺序后、快照推到之前，继续显示新顺序的时间。 */
const CONFIRM_MS = 2000;

export function SourcesPage(): JSX.Element {
  const host = usePageHost();
  const order = signal<readonly string[] | null>(null);
  const sources = () => {
    const wanted = order();
    if (wanted === null) return rssSources();
    const place = new Map(wanted.map((id, index) => [id, index]));
    return [...rssSources()].sort((a, b) => (place.get(a.sourceId) ?? wanted.length) - (place.get(b.sourceId) ?? wanted.length));
  };
  const reorder = async (items: readonly RssSourceDto[]) => {
    const next = items.map((item) => item.sourceId);
    order.set(next);
    const settle = () => order.update((current) => (current === next ? null : current));
    if (await reorderSources(host, next)) setTimeout(settle, CONFIRM_MS);
    else settle();
  };
  const enabled = () => rssSources().filter((source) => source.enabled);
  const add = () => router.present({ name: "addRssSource" });

  return (
    <Page
      title={t("rssSubscriptions")}
      variant="pushed"
      actions={[
        ...(enabled().length > 0
          ? [
              {
                id: "rss-refresh-all",
                icon: "rotate-cw",
                label: t("mobileRssRefreshAll"),
                busy: enabled().some(isRefreshing),
                disabled: session.readonly(),
                onPress: () => void refreshSources(host, enabled()),
              } as const,
            ]
          : []),
        { id: "rss-add", icon: "plus", label: t("appRssAdd"), disabled: session.readonly(), onPress: add },
      ]}
    >
      <OfflineNotice />
      <If
        when={rssSources().length > 0}
        else={
          <If when={daemonField("rssSources") !== undefined} else={<Skeleton height={144} />}>
            <EmptyState
              icon="rss"
              title={t("mobileRssEmptyTitle")}
              message={t("appRssEmptyMessage")}
              actions={[{ label: t("appRssAdd"), icon: "plus", disabled: session.readonly(), onPress: add }]}
            />
          </If>
        }
      >
        <Section footer={rssSources().length > 1 ? t("rssReorderSourceHint") : undefined}>
          <ReorderList
            items={sources()}
            keyOf={(source) => source.sourceId}
            labelOf={sourceDisplayName}
            onReorder={(items) => void reorder(items)}
            disabled={session.readonly()}
          >
            {(source) => <SourceRow source={source()} />}
          </ReorderList>
        </Section>
      </If>
    </Page>
  );
}

function SourceRow(props: { source: RssSourceDto }): JSX.Element {
  const failing = () => props.source.enabled && props.source.lastError !== "" && !isRefreshing(props.source);
  const status = () => {
    if (!props.source.enabled) return "idle";
    if (isRefreshing(props.source)) return "busy";
    return failing() ? "error" : "success";
  };
  const line = () => (props.source.enabled ? sourceStatusLine(translate, props.source, isRefreshing(props.source), clock()) : t("mobileRssDisabled"));
  return (
    <Row
      title={sourceDisplayName(props.source)}
      description={failing() ? undefined : line()}
      error={failing() ? line() : null}
      leading={
        <View class="size-6 items-center justify-center">
          <StatusDot status={status()} />
        </View>
      }
      onPress={() => router.push({ name: "rssSource", sourceId: props.source.sourceId })}
      testID={`rss-source:${props.source.sourceId}`}
    />
  );
}
