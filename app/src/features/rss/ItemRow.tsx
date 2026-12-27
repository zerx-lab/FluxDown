// 条目流的一行：左侧状态图形，右侧「下载」。整行打开详情。
import type { JSX } from "nsh";
import { View } from "nsh";
import { t } from "../../i18n";
import type { RssItemDto, RssSourceDto } from "../../shared/protocol";
import { openPage, pageIcon, router, usePageHost } from "../../shell";
import { session } from "../../store";
import { type ActionEntry, ContextMenu, Icon, IconButton, Row, SelectableRow, StatusDot, SwipeRow } from "../../ui";
import { copyText, itemBusy, itemProblem, runItems } from "./actions";
import { isPending, itemKey } from "./model";
import { hasTask, metaText, statusOf, titleText } from "./text";

export interface ItemRowProps {
  item: RssItemDto;
  source: RssSourceDto | undefined;
  /** 多个源混排时写出来源。 */
  showSource: boolean;
  unread: boolean;
  first: boolean;
  selecting: boolean;
  selected: boolean;
  onPick: (selected: boolean) => void;
}

export function ItemRow(props: ItemRowProps): JSX.Element {
  const host = usePageHost();
  const status = () => statusOf(props.item, props.source);
  const busy = () => itemBusy(props.item);
  const title = () => titleText(props.item);
  const linked = () => hasTask(props.item);
  const locked = () => session.readonly() || busy();
  const download = () => void runItems(host, [props.item], "download");
  const ignore = () => void runItems(host, [props.item], "ignore");
  const description = () =>
    [busy() ? t("rssActionPreparing") : status()?.text, metaText(props.item, props.showSource ? props.source : undefined)]
      .filter(Boolean)
      .join(" · ");

  const menu = (): ActionEntry[] => {
    const { item } = props;
    const entries: ActionEntry[] = [{ id: "select", label: t("mobileRssSelect"), icon: "square-check", onSelect: () => props.onPick(true) }];
    if (linked()) {
      entries.push({ id: "task", label: t("mobileRssOpenTask"), icon: "arrow-right", onSelect: () => router.open({ name: "task", taskId: item.taskId }) });
    }
    if (!locked()) {
      entries.push({ id: "download", label: t(linked() ? "rssActionRedownload" : "rssActionDownload"), icon: "download", onSelect: download });
      if (isPending(item)) entries.push({ id: "ignore", label: t("rssActionIgnore"), icon: "eye-off", onSelect: ignore });
    }
    if (item.link !== "") {
      entries.push("divider");
      entries.push({
        id: "page",
        label: t("detailOpenSourcePage"),
        icon: pageIcon(),
        onSelect: () => void openPage(item.link),
      });
      entries.push({ id: "copy", label: t("detailActionCopyLink"), icon: "copy", onSelect: () => void copyText(item.link) });
    }
    return entries;
  };

  return (
    <SelectableRow
      selecting={props.selecting}
      selected={props.selected}
      onSelect={(on) => props.onPick(on)}
      accessibilityLabel={`${title()}, ${description()}`}
      margin="page"
      testID={`rss-pick:${props.item.guid}`}
    >
      <SwipeRow
        id={itemKey(props.item)}
        disabled={props.selecting || locked()}
        leading={linked() ? undefined : { label: t("rssActionDownload"), icon: "download", onTrigger: download }}
        trailing={isPending(props.item) ? { label: t("rssActionIgnore"), icon: "eye-off", tone: "neutral", onTrigger: ignore } : undefined}
      >
        <ContextMenu title={title()} items={menu()} disabled={props.selecting}>
          <Row
            title={title()}
            description={props.unread ? `${t("rssStatusNew")} · ${description()}` : description()}
            error={itemProblem(props.item)}
            leading={
              <View class="size-6 items-center justify-center">
                <If when={status()} else={<If when={props.unread}><StatusDot status="active" /></If>}>
                  {(shown) => <Icon name={shown().icon} size={20} tone={shown().tone} />}
                </If>
              </View>
            }
            control={
              <If when={!linked()}>
                <IconButton
                  icon="download"
                  tone="primary"
                  label={`${t("rssActionDownload")} ${title()}`}
                  busy={busy()}
                  disabled={session.readonly()}
                  onPress={download}
                  testID={`rss-download:${props.item.guid}`}
                />
              </If>
            }
            onPress={() => router.present({ name: "rssItem", sourceId: props.item.sourceId, guid: props.item.guid })}
            accessory="none"
            margin="page"
            separator={!props.first}
            testID={`rss-item:${props.item.guid}`}
          />
        </ContextMenu>
      </SwipeRow>
    </SelectableRow>
  );
}
