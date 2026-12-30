// 添加订阅源：先由主机抓取并预览，确认内容后再保存。失败时说明原因，已填的内容都保留。
import type { JSX } from "nsh";
import { computed, signal, untracked, View } from "nsh";
import { t, translate } from "../../i18n";
import type { RssValidateRequest, RssValidateResponse } from "../../shared/protocol";
import type { SourceForm } from "../../shared/rss";
import { BUILTIN_PROVIDER_ID, buildSourceInput, filterRuleOf, initialSourceForm, previewRule, sameValidateRequest, validateRequestIssue, validateRequestOf } from "../../shared/rss";
import { OfflineNotice, PasteButton, reasonOf, router, type SheetControl, type Sheets, toast, usePageHost, usePageLeave, useUnsaved } from "../../shell";
import { session } from "../../store";
import { Banner, Button, Card, Disclosure, Field, Row, Section, Sheet, Text } from "../../ui";
import { reportFailure } from "./actions";
import type { SourcePatch } from "./editor";
import { rssSources } from "./feed";
import { DestinationRows, ProviderPart, RuleFields, RuleToggles, sizeRangeError } from "./FormRows";
import { matchText, PreviewRow } from "./PreviewRow";
import { hostFailure } from "./text";

/** 面板里只列前几条，计数仍按全部条目。 */
const PREVIEW_ROWS = 20;

interface Checked {
  request: RssValidateRequest;
  response: RssValidateResponse;
}

export function AddSourceSheet(props: { params: Sheets["addRssSource"]; sheet: SheetControl }): JSX.Element {
  const host = usePageHost();
  let left = false;
  usePageLeave("add", () => {
    left = true;
  });
  const given = untracked(() => props.params.url ?? "");
  const initial: SourceForm = { ...initialSourceForm(null), url: given };
  const form = signal(initial);
  const checked = signal<Checked | null>(null);
  /** 抓取没成功的原因，写在地址下面。 */
  const failure = signal<string | null>(null);
  /** 订阅没保存的原因，写在按钮旁：表单很长，写在上面可能看不到。 */
  const unsaved = signal<string | null>(null);
  const urlError = signal<string | null>(null);
  const configError = signal<string | null>(null);
  const working = signal<"check" | "subscribe" | null>(null);
  const busy = () => working() !== null;
  const advanced = signal(false);
  const filtering = signal(false);
  useUnsaved(() => working() !== "subscribe" && JSON.stringify(form()) !== JSON.stringify(initial), () => t("appRssAdd"));

  /** 预览只对抓取时的地址与登录信息有效。 */
  const preview = computed(() => {
    const result = checked();
    return result !== null && sameValidateRequest(result.request, validateRequestOf(form())) ? result.response : null;
  });
  const duplicate = () => rssSources().some((source) => source.url === form().url.trim());

  const change = (patch: SourcePatch) => {
    form.update((all) => ({ ...all, ...patch }));
    if ("url" in patch) urlError.set(null);
    if ("providerId" in patch || "providerConfig" in patch) configError.set(null);
    failure.set(null);
    unsaved.set(null);
  };

  const check = async () => {
    const request = validateRequestOf(untracked(form));
    const issue = validateRequestIssue(request);
    if (issue !== null) {
      (issue === "rssProviderConfigInvalid" ? configError : urlError).set(translate(issue));
      return;
    }
    working.set("check");
    failure.set(null);
    try {
      const response = await host.rpc.daemon.rss.validate(request);
      if (response.error === "") checked.set({ request, response });
      else failure.set(response.error);
    } catch (error) {
      failure.set(reasonOf(error, host.name()));
    } finally {
      working.set(null);
    }
  };

  const subscribe = async () => {
    const title = untracked(preview)?.feedTitle ?? null;
    const built = buildSourceInput(untracked(form), null, title);
    if (!built.ok) {
      unsaved.set(translate(built.key));
      return;
    }
    working.set("subscribe");
    unsaved.set(null);
    try {
      const { sourceId } = await host.rpc.daemon.rss.createSource(built.input);
      props.sheet.onClose();
      toast.show({
        text: t("mobileRssCreatedToast"),
        action: { label: t("appRssView"), onPress: () => router.open({ name: "rssSource", sourceId }, "rss") },
      });
    } catch (error) {
      if (left) reportFailure(error, host);
      else unsaved.set(hostFailure(error, host));
    } finally {
      working.set(null);
    }
  };

  if (given !== "" && !untracked(() => session.readonly())) void check();

  return (
    <Sheet
      {...props.sheet}
      title={t("appRssAdd")}
      size="full"
      footer={
        <If
          when={preview()}
          else={
            <Button block label={t("appRssCheck")} busy={busy()} disabled={session.readonly()} onPress={() => void check()} testID="rss-check" />
          }
        >
          <If when={unsaved()}>{(reason) => <Banner tone="error" title={t("appRssNotSaved")} message={reason()} />}</If>
          <Button
            block
            label={t("rssWizardSubscribe")}
            busy={busy()}
            disabled={session.readonly() || sizeRangeError(form()) !== null}
            onPress={() => void subscribe()}
            testID="rss-subscribe"
          />
        </If>
      }
    >
      <OfflineNotice />
      <ProviderPart
        saved={false}
        form={form()}
        error={(key) => (key === "providerConfig" ? configError() : null)}
        readOnly={busy()}
        onChange={change}
      />
      <Field
        label={t(form().providerId === BUILTIN_PROVIDER_ID ? "appRssUrl" : "rssProviderUrlLabel")}
        kind="url"
        placeholder={t("rssUrlHint")}
        hint={duplicate() ? t("appRssDuplicateSource") : form().providerId === BUILTIN_PROVIDER_ID ? t("appRssUrlHint") : undefined}
        error={urlError()}
        value={form().url}
        onChange={(url) => change({ url })}
        autoFocus={given === ""}
        readOnly={busy()}
        returnKey="go"
        onSubmit={() => {
          if (!session.readonly() && !busy() && untracked(preview) === null) void check();
        }}
        trailing={<PasteButton onPaste={(text) => change({ url: text.trim() })} />}
        testID="rss-new-url"
      />
      <If when={failure()}>
        {(reason) => <Banner tone="error" title={t("rssEmptyError")} message={`${reason()}\n${t("appRssFailureHelp")}`} />}
      </If>
      <Disclosure title={t("appRssAccess")} open={advanced()} onOpenChange={(open) => advanced.set(open)} testID="rss-new-access">
        <Field label={t("rssCookiesLabel")} kind="code" placeholder={t("rssCookiesHint")} value={form().cookies} onChange={(cookies) => change({ cookies })} readOnly={busy()} testID="rss-new-cookies" />
        <Field label={t("rssUserAgentLabel")} kind="code" placeholder={t("rssInheritGlobalHint")} value={form().userAgent} onChange={(userAgent) => change({ userAgent })} readOnly={busy()} testID="rss-new-ua" />
        <Field label={t("rssProxyLabel")} kind="url" placeholder={t("rssInheritGlobalHint")} value={form().proxyUrl} onChange={(proxyUrl) => change({ proxyUrl })} readOnly={busy()} testID="rss-new-proxy" />
      </Disclosure>
      <If when={preview()}>
        {(response) => (
          <Setup
            form={form()}
            response={response()}
            onChange={change}
            filtering={filtering()}
            onFiltering={(open) => filtering.set(open)}
          />
        )}
      </If>
    </Sheet>
  );
}

/** 抓取成功后出现：叫什么、下载什么、放到哪里。 */
function Setup(props: {
  form: SourceForm;
  response: RssValidateResponse;
  onChange: (patch: SourcePatch) => void;
  filtering: boolean;
  onFiltering: (open: boolean) => void;
}): JSX.Element {
  const rows = computed(() => previewRule(filterRuleOf(props.form), props.response.items));
  const hidden = () => rows().length - PREVIEW_ROWS;
  return (
    <View class="gap-6 self-stretch">
      <Field label={t("rssNameLabel")} placeholder={props.response.feedTitle || t("rssNameHint")} value={props.form.name} onChange={(name) => props.onChange({ name })} testID="rss-new-name" />
      <Section title={t("appRssAuto")} footer={props.form.autoDownload ? t("rssWizardSeedNote") : undefined}>
        <Row
          title={t("rssAutoDownloadLabel")}
          description={t("rssAutoDownloadDesc")}
          toggle={{ checked: props.form.autoDownload, onChange: (autoDownload) => props.onChange({ autoDownload }) }}
          testID="rss-new-auto"
        />
        <DestinationRows form={props.form} onChange={props.onChange} />
      </Section>
      <Disclosure title={t("rssTabFilter")} open={props.filtering} onOpenChange={props.onFiltering} testID="rss-new-rules">
        <RuleFields form={props.form} onChange={props.onChange} />
        <Card>
          <RuleToggles form={props.form} onChange={props.onChange} />
        </Card>
      </Disclosure>
      <Section
        title={rows().length > 0 ? matchText(rows()) : t("rssEmptyTitle")}
        description={rows().length > 0 ? undefined : t("appRssFeedEmpty")}
        footer={hidden() > 0 ? t("appRssMoreItems", { n: hidden() }) : undefined}
        plain={rows().length === 0}
      >
        <Each of={rows().slice(0, PREVIEW_ROWS)} key={(row) => row.item.guid}>
          {(row, index) => <PreviewRow row={row()} first={index() === 0} />}
        </Each>
      </Section>
    </View>
  );
}
