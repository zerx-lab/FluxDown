// 一个订阅源：更新状态、自动下载、规则、保存位置与连接方式。除过滤规则外改动立即生效。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { fmt, t } from "../../i18n";
import type { RssSourceDto } from "../../shared/protocol";
import { filterRuleOf, sourceDisplayName } from "../../shared/rss";
import { OfflineNotice, router, useClosePage, usePageHost } from "../../shell";
import { daemonField, session } from "../../store";
import { Banner, Button, Card, CommitNumber, CommitText, EmptyState, Page, Row, Section, Skeleton } from "../../ui";
import { deleteSource, ignoreAllNew, isRefreshing, refreshSources, settleBacklog } from "./actions";
import { clock } from "./clock";
import { failureText } from "./text";
import { type SourceEditor, useSourceEditor } from "./editor";
import { DestinationRows, ProviderPart } from "./FormRows";

const MAX_PER_FETCH = 100;

interface PartProps {
  source: RssSourceDto;
  editor: SourceEditor;
}

export function SourcePage(props: { params: { sourceId: string } }): JSX.Element {
  const editor = useSourceEditor(usePageHost(), untracked(() => props.params.sourceId));
  const name = () => {
    const source = editor.source();
    return source === undefined ? t("rssSourceLabel") : sourceDisplayName(source);
  };
  return (
    <Page title={name()} variant="pushed">
      <OfflineNotice />
      <If when={editor.source()} else={<Missing />}>
        {(source) => (
          <>
            <StatusPart source={source()} editor={editor} />
            <DownloadPart source={source()} editor={editor} />
            <Section title={t("appRssDestination")}>
              <DestinationRows form={editor.form()} onChange={(patch) => void editor.save(patch)} error={editor.error} />
            </Section>
            <ConnectionPart source={source()} editor={editor} />
            <DangerPart source={source()} editor={editor} />
          </>
        )}
      </If>
    </Page>
  );
}

function StatusPart(props: PartProps): JSX.Element {
  const host = usePageHost();
  const refreshing = () => isRefreshing(props.source);
  const failed = () => props.source.lastError !== "" && !refreshing();
  const lastUpdate = () => {
    if (refreshing()) return t("rssRefreshing");
    return props.source.lastSuccessAt > 0 ? t("rssLastFetch", { when: fmt.relative(props.source.lastSuccessAt, clock()) }) : t("rssNeverFetched");
  };
  return (
    <>
      <If when={failed()}>
        <Banner
          tone="error"
          title={props.source.failCount > 1 ? t("rssFailedTimes", { n: props.source.failCount }) : t("rssEmptyError")}
          message={failureText(props.source, t("appRssFailureHelp"))}
        />
      </If>
      <Section>
        <Row
          title={t("rssEnabledLabel")}
          description={t("rssEnabledDesc")}
          toggle={{ checked: props.editor.form().enabled, onChange: (enabled) => void props.editor.save({ enabled }) }}
          error={props.editor.error("enabled")}
          readOnly={session.readonly()}
          testID="rss-enabled"
        />
        <Row
          title={t("appRssUpdate")}
          description={lastUpdate()}
          trailing={
            <Button
              variant="secondary"
              size="sm"
              label={t("rssRefreshNow")}
              busy={refreshing()}
              disabled={session.readonly()}
              onPress={() => void refreshSources(host, [props.source])}
              testID="rss-refresh"
            />
          }
        />
      </Section>
    </>
  );
}

function DownloadPart(props: PartProps): JSX.Element {
  const host = usePageHost();
  const asking = signal(false);
  const setAuto = async (autoDownload: boolean) => {
    if (autoDownload) {
      asking.set(true);
      const proceed = await settleBacklog(host, untracked(() => props.source));
      asking.set(false);
      if (!proceed) return;
    }
    await props.editor.save({ autoDownload });
  };
  const rules = () => {
    const rule = filterRuleOf(props.editor.form());
    const parts = [
      rule.include.trim() && t("appRssRuleInclude", { text: rule.include.trim() }),
      rule.exclude.trim() && t("appRssRuleExclude", { text: rule.exclude.trim() }),
      rule.sizeMinBytes > 0 && `≥ ${fmt.bytes(rule.sizeMinBytes)}`,
      rule.sizeMaxBytes > 0 && `≤ ${fmt.bytes(rule.sizeMaxBytes)}`,
      rule.smartEpisode && t("rssSmartEpisodeLabel"),
    ].filter(Boolean);
    return parts.length > 0 ? parts.join(" · ") : t("appRssNoRules");
  };
  return (
    <Section title={t("appRssAuto")}>
      <Row
        title={t("rssAutoDownloadLabel")}
        description={t("rssAutoDownloadDesc")}
        toggle={{ checked: asking() || props.editor.form().autoDownload, onChange: (on) => void setAuto(on) }}
        error={props.editor.error("autoDownload")}
        readOnly={session.readonly() || asking()}
        testID="rss-auto"
      />
      <Row title={t("rssTabFilter")} description={rules()} onPress={() => router.push({ name: "rssRules", sourceId: props.source.sourceId })} testID="rss-rules-open" />
      <If when={props.editor.form().autoDownload}>
        <Row
          title={t("rssStartPausedLabel")}
          description={t("rssStartPausedDesc")}
          toggle={{ checked: props.editor.form().startPaused, onChange: (startPaused) => void props.editor.save({ startPaused }) }}
          error={props.editor.error("startPaused")}
          readOnly={session.readonly()}
          testID="rss-start-paused"
        />
        <Row
          title={t("rssNotifyLabel")}
          description={t("rssNotifyDesc")}
          toggle={{ checked: props.editor.form().notifyOnDownload, onChange: (notifyOnDownload) => void props.editor.save({ notifyOnDownload }) }}
          error={props.editor.error("notifyOnDownload")}
          readOnly={session.readonly()}
          testID="rss-notify"
        />
        <CommitNumber
          name="maxPerFetch"
          label={t("rssMaxPerFetchLabel")}
          hint={t("appRssMaxPerFetchHint")}
          min={1}
          max={MAX_PER_FETCH}
          value={Number(props.editor.form().maxPerFetch)}
          error={props.editor.error("maxPerFetch")}
          readOnly={session.readonly()}
          onSave={(count) => void props.editor.save({ maxPerFetch: String(count) })}
          testID="rss-max"
        />
      </If>
    </Section>
  );
}

function ConnectionPart(props: PartProps): JSX.Element {
  return (
    <Section title={t("appRssConnection")}>
      <ProviderPart saved form={props.editor.form()} error={props.editor.error} readOnly={session.readonly()} onChange={(patch) => props.editor.save(patch)} />
      <CommitText
        name="name"
        label={t("rssNameLabel")}
        placeholder={t("rssNameHint")}
        value={props.editor.form().name}
        error={props.editor.error("name")}
        readOnly={session.readonly()}
        onSave={(name) => void props.editor.save({ name })}
        testID="rss-name"
      />
      <CommitText
        name="url"
        label={t("appRssUrl")}
        hint={t("appRssUrlChangeHint")}
        kind="url"
        value={props.editor.form().url}
        error={props.editor.error("url")}
        readOnly={session.readonly()}
        onSave={(url) => void props.editor.save({ url })}
        testID="rss-url"
      />
      <CommitText
        name="cookies"
        label={t("rssCookiesLabel")}
        placeholder={t("rssCookiesHint")}
        kind="code"
        value={props.editor.form().cookies}
        error={props.editor.error("cookies")}
        readOnly={session.readonly()}
        onSave={(cookies) => void props.editor.save({ cookies })}
        testID="rss-cookies"
      />
      <CommitText
        name="userAgent"
        label={t("rssUserAgentLabel")}
        placeholder={t("rssInheritGlobalHint")}
        kind="code"
        value={props.editor.form().userAgent}
        error={props.editor.error("userAgent")}
        readOnly={session.readonly()}
        onSave={(userAgent) => void props.editor.save({ userAgent })}
        testID="rss-ua"
      />
      <CommitText
        name="proxyUrl"
        label={t("rssProxyLabel")}
        placeholder={t("rssInheritGlobalHint")}
        kind="url"
        value={props.editor.form().proxyUrl}
        error={props.editor.error("proxyUrl")}
        readOnly={session.readonly()}
        onSave={(proxyUrl) => void props.editor.save({ proxyUrl })}
        testID="rss-proxy"
      />
      <Row
        title={t("rssSendRefererLabel")}
        description={t("appRssRefererHint")}
        toggle={{ checked: props.editor.form().sendReferer, onChange: (sendReferer) => void props.editor.save({ sendReferer }) }}
        error={props.editor.error("sendReferer")}
        readOnly={session.readonly()}
        testID="rss-referer"
      />
    </Section>
  );
}

function DangerPart(props: PartProps): JSX.Element {
  const host = usePageHost();
  const closePage = useClosePage();
  const removing = signal(false);
  const remove = async () => {
    if (untracked(removing)) return;
    removing.set(true);
    try {
      if (await deleteSource(host, untracked(() => props.source))) closePage();
    } finally {
      removing.set(false);
    }
  };
  return (
    <Card>
      <If when={props.source.unreadCount > 0}>
        <Row
          title={t("appRssIgnoreAll", { n: props.source.unreadCount })}
          icon="eye-off"
          accessory="none"
          readOnly={session.readonly()}
          onPress={() => void ignoreAllNew(host, props.source)}
          testID="rss-ignore-all"
        />
      </If>
      <Row title={t("rssDeleteSource")} icon="trash-2" tone="destructive" accessory="none" busy={removing()} readOnly={session.readonly()} onPress={() => void remove()} testID="rss-delete" />
    </Card>
  );
}

function Missing(): JSX.Element {
  return (
    <If when={daemonField("rssSources") !== undefined} else={<Skeleton height={160} />}>
      <EmptyState icon="rss" title={t("appRssSourceGone")} message={t("appRssSourceGoneMessage")} actions={[{ label: t("back"), onPress: () => router.pop() }]} />
    </If>
  );
}
