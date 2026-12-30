// 识别结果：一个链接看名字、大小与站点；多个链接列出前几条，其余在完整清单里。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { fmt, t } from "../../../i18n";
import { browserAvailable } from "../../../shell";
import { animateNextUpdate } from "../../../theme";
import { Banner, Button, Row, Section, Text } from "../../../ui";
import type { NewTaskForm } from "../form";
import { isPlaylistUrl, useSettled } from "../lookups";
import type { LineIssue } from "../recognize";
import { AllLinksSheet } from "./AllLinksSheet";
import type { Duplicates } from "./duplicates";
import { createRenaming, FileRow, LinkRow } from "./LinkRow";
import { isPage, issueText } from "./text";

/** 面板里直接列出的条数；更多的进完整清单，不一次建出几千行。 */
const PREVIEW = 4;
const MAX_ISSUES = 3;
/** 主机只按后缀认视频流；DASH 清单不在 `isPlaylistUrl` 里。 */
const DASH_URL = /^[^?#]*\.mpd(?:$|[?#])/i;
/** 正在打字时网址还不完整，停一会儿再说认不出。 */
const ISSUE_DELAY_MS = 700;

export interface ResultsSectionProps {
  form: NewTaskForm;
  duplicates: Duplicates;
  /** 在内置浏览器里打开网页；没有页面可去时不给。 */
  onBrowse?: (url: string) => void;
}

export function ResultsSection(props: ResultsSectionProps): JSX.Element {
  const listing = signal(false);
  const renaming = createRenaming();
  const links = () => props.form.links();
  // 链接删掉后改名也作废：表单里的名字已经清除，再粘贴同一条时不能接着显示旧的。
  effect(() => {
    const editing = renaming.current();
    if (editing !== null && !links().some(({ url }) => url === editing.url)) renaming.current.set(null);
  });
  const files = () => props.form.files();
  const total = () => links().length + files().length;
  const only = () => (total() === 1 ? links()[0] : undefined);
  const known = () => props.duplicates.known();
  const removeKnown = () => {
    animateNextUpdate();
    props.form.remove([...untracked(known).keys()]);
  };
  /** 来源认定是视频流、但从地址看不出来的：只发链接过去，那台设备认不出。 */
  const unseenStream = () =>
    props.form.destination().kind === "devices" && links().some(({ url, stream }) => stream && !isPlaylistUrl(url) && !DASH_URL.test(url));
  /** 从内置浏览器来的不再送回去。 */
  const canBrowse = () => props.onBrowse !== undefined && browserAvailable() && props.form.capture?.source !== "browser";
  const summary = () => {
    const parts: string[] = [];
    if (props.form.repeated() > 0) parts.push(t("appNewRepeated", { n: props.form.repeated() }));
    if (known().size > 0) parts.push(t("appNewKnownCount", { n: known().size }));
    return parts.length === 0 ? undefined : parts.join(" · ");
  };
  return (
    <>
      <If
        when={only()}
        else={
          <If when={total() > 0}>
            <Section
              title={links().length === 0 ? t("appNewFileCount", { n: files().length }) : t("appNewLinkCount", { n: total() })}
              description={summary()}
              action={
                <If when={known().size > 0 && known().size < total()}>
                  <Button
                    variant="ghost"
                    size="sm"
                    label={t("appNewRemoveKnown", { n: known().size })}
                    disabled={props.form.busy()}
                    onPress={removeKnown}
                    testID="new-remove-known"
                  />
                </If>
              }
              testID="new-results"
            >
              <Each of={files().slice(0, PREVIEW)} key={(file) => file.item.key}>
                {(file) => <FileRow form={props.form} file={file()} size={file().item.size === null ? "" : fmt.bytes(file().item.size ?? 0)} />}
              </Each>
              <Each of={links().slice(0, Math.max(0, PREVIEW - files().length))} key={(link) => link.url}>
                {(link) => (
                  <LinkRow form={props.form} link={link()} renaming={renaming} note={known().has(link().url) ? t("appNewInList") : undefined} />
                )}
              </Each>
              <If when={total() > PREVIEW}>
                <Row title={t("appNewShowAll", { n: total() })} icon="list" onPress={() => listing.set(true)} testID="new-show-all" />
              </If>
            </Section>
          </If>
        }
      >
        {(link) => (
          <Section testID="new-results">
            <LinkRow form={props.form} link={link()} renaming={renaming} probe={props.form.probe()} />
            <If when={canBrowse() && isPage(link(), props.form.probe())}>
              <Row
                title={t("appWebOpenHere")}
                icon="globe"
                tone="primary"
                accessory="none"
                readOnly={props.form.busy()}
                onPress={() => props.onBrowse?.(link().url)}
                testID="new-open-browser"
              />
            </If>
          </Section>
        )}
      </If>
      <If when={props.duplicates.fileExists()}>
        <Text variant="meta" tone="muted">
          {t("appNewFileExists")}
        </Text>
      </If>
      <If when={unseenStream()}>
        <Banner tone="warning" title={t("appNewStreamDeviceTitle")} message={t("appNewStreamDevice")} />
      </If>
      <Issues form={props.form} />
      <AllLinksSheet open={listing()} form={props.form} known={known()} onClose={() => listing.set(false)} />
    </>
  );
}

function Issues(props: { form: NewTaskForm }): JSX.Element {
  const issues = useSettled(() => props.form.issues(), ISSUE_DELAY_MS);
  /** 整行都不能下载的，与同一行里有链接、只是多出来的文字，分开说。 */
  const failed = () => issues().filter((issue) => issue.reason !== "unused");
  return (
    <>
      <If when={failed().length > 0}>
        <Banner
          tone="warning"
          title={t("appNewIssues", { n: failed().length })}
          message={listed(failed(), (issue) => t("appNewIssueLine", { text: clip(issue.text), reason: issueText(issue) }))}
        />
      </If>
      <UnusedText issues={issues().filter((issue) => issue.reason === "unused")} />
      <If when={props.form.rangeLimitExceeded()}>
        <Banner tone="warning" title={t("appNewRangeTitle")} message={t("appNewRangeMessage")} />
      </If>
    </>
  );
}

/** 有链接、只是多出来的文字；没有时不显示。 */
export function UnusedText(props: { issues: readonly LineIssue[] }): JSX.Element {
  return (
    <If when={props.issues.length > 0}>
      <Banner tone="info" title={t("appNewIssueUnused")} message={listed(props.issues, (issue) => clip(issue.text))} />
    </If>
  );
}

function listed(issues: readonly LineIssue[], line: (issue: LineIssue) => string): string {
  const shown = issues.slice(0, MAX_ISSUES).map(line);
  const more = issues.length - MAX_ISSUES;
  return (more > 0 ? [...shown, t("offlineInvalidMore", { n: more })] : shown).join("\n");
}

const CLIP = 48;
const clip = (text: string): string => (text.length > CLIP ? `${text.slice(0, CLIP)}…` : text);
