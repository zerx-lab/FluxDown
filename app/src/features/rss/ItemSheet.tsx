// 一个条目的详情：完整标题、状态与原因、图片、来源页。
import type { JSX } from "nsh";
import { Image, resource, signal, untracked, View } from "nsh";
import { native } from "../../bridge";
import { fmt, t } from "../../i18n";
import type { RssItemDto } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { sourceDisplayName } from "../../shared/rss";
import { browserAvailable, OfflineNotice, openPage, pageIcon, router, type SheetControl, type Sheets, usePageHost } from "../../shell";
import { session } from "../../store";
import { Button, Card, EmptyState, Row, Sheet, Skeleton, Text } from "../../ui";
import { itemBusy, itemProblem, loadImage, runItems } from "./actions";
import { findItem, followItems, rssSource } from "./feed";
import { isPending } from "./model";
import { episodeText, hasTask, hostFailure, statusOf, titleText } from "./text";

const MAX_IMAGES = 4;

export function ItemSheet(props: { params: Sheets["rssItem"]; sheet: SheetControl }): JSX.Element {
  const { sourceId, guid } = untracked(() => props.params);
  followItems(() => [sourceId]);
  const item = () => findItem(sourceId, guid);

  return (
    <Sheet {...props.sheet} title={t("appRssItem")} footer={<If when={item()}>{(current) => <Actions item={current()} onClose={props.sheet.onClose} />}</If>}>
      <OfflineNotice />
      <If when={item()} else={<EmptyState icon="rss" title={t("appRssItemGone")} />}>
        {(current) => <Details item={current()} onClose={props.sheet.onClose} />}
      </If>
    </Sheet>
  );
}

function Details(props: { item: RssItemDto; onClose: () => void }): JSX.Element {
  const source = () => rssSource(props.item.sourceId);
  const images = () => Array.from({ length: Math.min(props.item.imageCount ?? 0, MAX_IMAGES) }, (_, index) => index);
  const published = () => (props.item.pubDate > 0 ? fmt.dateTime(props.item.pubDate) : t("appRssNoDate"));
  const openSource = () => {
    // 在应用里打开时面板会盖住网页。
    if (untracked(browserAvailable)) props.onClose();
    void openPage(props.item.link);
  };
  // 面板打开时提示条不出现，复制的结果写在这一行。
  const copied = signal<{ error: string | null } | null>(null);
  const copy = async () => {
    try {
      await native.clipboard.write({ text: untracked(() => props.item.link) });
      copied.set({ error: null });
    } catch (error) {
      copied.set({ error: hostFailure(error) });
    }
  };
  return (
    <>
      <Text variant="heading" selectable>
        {titleText(props.item)}
      </Text>
      <Each of={images()} key={(index) => String(index)}>
        {(index) => <ItemImage item={props.item} index={index()} />}
      </Each>
      <Card>
        <Row title={t("appRssState")} value={statusOf(props.item, source())?.text ?? t("rssStatusNew")} error={itemProblem(props.item)} testID="rss-item-state" />
        <If when={source()}>{(current) => <Row title={t("rssSourceLabel")} value={sourceDisplayName(current())} />}</If>
        <Row title={t("rssPublishedAt")} value={published()} />
        <Row title={t("appRssSize")} value={props.item.enclosureLength > 0 ? fmt.bytes(props.item.enclosureLength) : t("appRssSizeUnknown")} />
        <If when={episodeText(props.item.episodeKey)}>{(episode) => <Row title={t("appRssEpisodeLabel")} value={episode()} />}</If>
      </Card>
      <If when={props.item.link !== ""}>
        <Card>
          <Row
            title={t("detailOpenSourcePage")}
            icon={pageIcon()}
            accessory={browserAvailable() ? "chevron" : "external"}
            onPress={openSource}
            testID="rss-item-page"
          />
          <Row
            title={t("detailActionCopyLink")}
            icon="copy"
            accessory="none"
            value={copied()?.error === null ? t("mobileRssCopied") : undefined}
            error={copied()?.error}
            onPress={() => void copy()}
            testID="rss-item-copy"
          />
        </Card>
      </If>
    </>
  );
}

function Actions(props: { item: RssItemDto; onClose: () => void }): JSX.Element {
  const host = usePageHost();
  const linked = () => hasTask(props.item);
  const openTask = () => {
    const { taskId } = props.item;
    props.onClose();
    router.open({ name: "task", taskId });
  };
  return (
    <>
      <If when={linked()}>
        <Button block label={t("mobileRssOpenTask")} onPress={openTask} testID="rss-item-task" />
      </If>
      <Button
        block
        variant={linked() ? "secondary" : "primary"}
        icon="download"
        label={t(linked() ? "rssActionRedownload" : "rssActionDownload")}
        busy={itemBusy(props.item)}
        disabled={session.readonly()}
        onPress={() => void runItems(host, [props.item], "download")}
        testID="rss-item-download"
      />
      <If when={isPending(props.item)}>
        <Button
          block
          variant="secondary"
          icon="eye-off"
          label={t("rssActionIgnore")}
          disabled={session.readonly() || itemBusy(props.item)}
          onPress={() => void runItems(host, [props.item], "ignore")}
          testID="rss-item-ignore"
        />
      </If>
    </>
  );
}

function ItemImage(props: { item: RssItemDto; index: number }): JSX.Element {
  const host = usePageHost();
  const { item, index } = untracked(() => ({ item: props.item, index: props.index }));
  const image = resource(() => loadImage(host, item, index));
  const problem = () => {
    const error = image.error();
    if (error === undefined || error === null) return null;
    return t(error instanceof RpcError && error.data?.reason === "rssImageProxyUnverifiable" ? "rssImageProxyUnverifiable" : "rssImageLoadFailed");
  };
  return (
    <If when={problem()} else={
      <If when={image()} else={<Skeleton height={200} />}>
        {(url) => (
          <View class="overflow-hidden rounded-control bg-muted">
            <Image src={url()} style={{ width: "100%", height: 200, objectFit: "contain" }} accessibilityLabel={t("appRssImage", { n: index + 1 })} />
          </View>
        )}
      </If>
    }>
      {(text) => (
        <Text variant="meta" tone="muted">
          {text()}
        </Text>
      )}
    </If>
  );
}
