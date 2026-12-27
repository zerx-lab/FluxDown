// 过滤规则：边改边对已收到的条目试跑。写到一半的规则不能生效，所以这一页要按「保存」。
import type { JSX } from "nsh";
import { computed, List, signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import type { RssItemDto } from "../../shared/protocol";
import type { RssFilterRule, RssPreviewRow, SourceForm } from "../../shared/rss";
import { filterRuleOf, previewRule } from "../../shared/rss";
import { reasonOf, useClosePage, usePageHost, usePageState, useUnsaved } from "../../shell";
import { session } from "../../store";
import { Button, Card, EmptyState, Page, PAGE_COLUMN, PAGE_MARGIN, SectionHeader, Skeleton, Text, usePageScroll } from "../../ui";
import { type SourceEditor, type SourcePatch, useSourceEditor } from "./editor";
import { followItems, retryItems, sourceItems } from "./feed";
import { RuleFields, RuleToggles, sizeRangeError } from "./FormRows";
import { itemKey } from "./model";
import { matchText, PreviewRow } from "./PreviewRow";

const NO_ITEMS: readonly RssItemDto[] = [];

const sameRule = (a: RssFilterRule, b: RssFilterRule): boolean =>
  a.include.trim() === b.include.trim() &&
  a.exclude.trim() === b.exclude.trim() &&
  a.useRegex === b.useRegex &&
  a.smartEpisode === b.smartEpisode &&
  a.sizeMinBytes === b.sizeMinBytes &&
  a.sizeMaxBytes === b.sizeMaxBytes;

export function RulesPage(props: { params: { sourceId: string } }): JSX.Element {
  const { sourceId } = untracked(() => props.params);
  const editor = useSourceEditor(usePageHost(), sourceId);
  const draft = usePageState<SourcePatch>("draft", () => ({}));
  const saving = signal(false);
  const closePage = useClosePage();
  followItems(() => [sourceId]);

  const form = (): SourceForm => ({ ...editor.form(), ...draft() });
  const rule = computed(() => filterRuleOf(form()));
  const rows = computed(() => previewRule(rule(), [...(sourceItems(sourceId)?.items ?? NO_ITEMS)]));
  /** 正在保存的已经算进 `editor.form()`。 */
  const dirty = () => !sameRule(rule(), filterRuleOf(editor.form()));
  useUnsaved(dirty, () => t("rssTabFilter"));

  const save = async () => {
    saving.set(true);
    const saved = await editor.save(untracked(draft));
    saving.set(false);
    if (saved) closePage();
  };

  return (
    <Page
      title={t("rssTabFilter")}
      variant="pushed"
      scroll={false}
      footer={
        <>
          <If when={rows().length > 0}>
            <View accessibilityLiveRegion="polite" accessible accessibilityLabel={matchText(rows())}>
              <Text weight="medium" align="center" numeric testID="rss-match">
                {matchText(rows())}
              </Text>
            </View>
          </If>
          <Button
            block
            label={t("mobileRssSave")}
            busy={saving()}
            disabled={session.readonly() || !dirty() || sizeRangeError(form()) !== null}
            onPress={() => void save()}
            testID="rss-rules-save"
          />
        </>
      }
    >
      <RuleList sourceId={sourceId} form={form()} editor={editor} rows={rows()} onChange={(patch) => draft.update((all) => ({ ...all, ...patch }))} />
    </Page>
  );
}

function RuleList(props: {
  sourceId: string;
  form: SourceForm;
  editor: SourceEditor;
  rows: readonly RssPreviewRow[];
  onChange: (patch: SourcePatch) => void;
}): JSX.Element {
  const page = usePageScroll(() => props.rows, (row) => itemKey(row.item));
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={72}
      keyboardShouldPersistTaps="handled"
      testID="rss-rules"
      header={
        <>
          {page.header()}
          <View class={`gap-6 pb-4 pt-4 ${PAGE_COLUMN} ${PAGE_MARGIN}`}>
            <Text variant="meta" tone="muted">
              {t("appRssRulesScope")}
            </Text>
            <RuleFields form={props.form} onChange={props.onChange} error={props.editor.error} />
            <Card>
              <RuleToggles form={props.form} onChange={props.onChange} />
            </Card>
          </View>
          <View class={PAGE_COLUMN}>
            <SectionHeader title={t("appRssPreview")} />
          </View>
        </>
      }
      empty={<PreviewEmpty sourceId={props.sourceId} />}
    >
      {(row, index) => (
        <View class={PAGE_COLUMN}>
          <PreviewRow row={row()} first={index() === 0} margin="page" />
        </View>
      )}
    </List>
  );
}

function PreviewEmpty(props: { sourceId: string }): JSX.Element {
  const host = usePageHost();
  const loaded = () => sourceItems(props.sourceId);
  return (
    <If
      when={loaded()?.items}
      else={
        <If when={loaded()?.error} else={<View class="p-4"><Skeleton height={72} /></View>}>
          {(error) => (
            <EmptyState
              icon="circle-alert"
              title={t("appRssLoadFailed")}
              message={reasonOf(error(), host.name())}
              actions={[{ label: t("rssEmptyRetry"), onPress: () => retryItems([props.sourceId]) }]}
            />
          )}
        </If>
      }
    >
      <EmptyState icon="rss" title={t("rssEmptyTitle")} message={t("appRssPreviewEmpty")} />
    </If>
  );
}
