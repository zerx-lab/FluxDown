// 规则预览的一行：会不会下载，以及为什么。
import type { JSX } from "nsh";
import { fmt, t, translate } from "../../i18n";
import type { RssPreviewRow } from "../../shared/rss";
import { rejectReasonKey } from "../../shared/rss";
import { Icon, Row, type RowMargin } from "../../ui";
import { episodeText, titleText } from "./text";

export const matchText = (rows: readonly RssPreviewRow[]): string =>
  t("appRssMatch", { total: rows.length, n: rows.filter((row) => row.verdict.accepted).length });

export function PreviewRow(props: { row: RssPreviewRow; first: boolean; margin?: RowMargin }): JSX.Element {
  const accepted = () => props.row.verdict.accepted;
  const reason = () => {
    const { verdict } = props.row;
    const key = verdict.accepted ? null : rejectReasonKey(verdict.reason);
    return key && translate(key);
  };
  const description = () => {
    const { item, verdict } = props.row;
    return [
      t(accepted() ? "appRssMatched" : "appRssExcluded"),
      reason(),
      episodeText(verdict.episodeKey),
      item.enclosureLength > 0 ? fmt.bytes(item.enclosureLength) : null,
    ]
      .filter(Boolean)
      .join(" · ");
  };
  return (
    <Row
      title={titleText(props.row.item)}
      description={description()}
      leading={<Icon name={accepted() ? "circle-check" : "funnel-x"} size={20} tone={accepted() ? "success" : "muted"} />}
      readOnly={!accepted()}
      margin={props.margin}
      separator={!props.first}
      testID={`rss-preview:${props.row.item.guid}`}
    />
  );
}
