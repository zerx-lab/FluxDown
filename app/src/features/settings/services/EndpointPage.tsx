// 新增或编辑一个推送目标。写到一半的设置不能生效，所以这一页要按「保存」；测试用的是正在编辑的内容。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t, translate } from "../../../i18n";
import type { WebhookPresetDto } from "../../../shared/protocol";
import { DEFAULT_EVENTS, type EndpointSpec, PRESET_CUSTOM, type TestReport, testReport, urlErrorKey, urlHintKey, WEBHOOK_EVENTS } from "../../../shared/webhooks";
import { confirm, HostTag, OfflineNotice, reasonOf, router, toast, useClosePage, usePageHost, usePageState, useUnsaved } from "../../../shell";
import { Banner, Button, Card, EmptyState, Field, Page, Row, Section, SelectSheet } from "../../../ui";
import { createEdits } from "../../sync/data";
import { AdvancedFields, blankHeader, type HeaderRow, headersOf } from "./EndpointAdvanced";
import { blankId, endpoints, eventNames, healthOf, queueName, saveEndpoint, testEndpoint, writer } from "./webhooks";

export type EndpointDraft = Omit<EndpointSpec, "headers"> & { headers: readonly HeaderRow[]; signed: boolean };

const draftOf = (existing: EndpointSpec | undefined): EndpointDraft => ({
  id: existing?.id ?? blankId(),
  name: existing?.name ?? "",
  preset: existing?.preset || PRESET_CUSTOM,
  url: existing?.url ?? "",
  enabled: existing?.enabled ?? true,
  events: existing?.events ?? [...DEFAULT_EVENTS],
  queueId: existing?.queueId ?? "",
  headers: Object.entries(existing?.headers ?? {}).map(([name, value]) => blankHeader(name, value)),
  bodyTemplate: existing?.bodyTemplate ?? "",
  signSecret: existing?.signSecret ?? "",
  signed: (existing?.signSecret ?? "") !== "",
  allowHttp: existing?.allowHttp ?? false,
  useProxy: existing?.useProxy ?? false,
});

const specOf = ({ signed, headers, ...draft }: EndpointDraft): EndpointSpec => ({
  ...draft,
  name: draft.name.trim(),
  url: draft.url.trim(),
  events: WEBHOOK_EVENTS.map((event) => event.wire).filter((wire) => draft.events.includes(wire)),
  headers: headersOf(headers),
  signSecret: signed ? draft.signSecret.trim() : "",
});

const sameSpec = (a: EndpointDraft, b: EndpointDraft): boolean => JSON.stringify(specOf(a)) === JSON.stringify(specOf(b));

interface Catalog {
  presets: readonly WebhookPresetDto[];
  variables: readonly string[];
}

const NO_CATALOG: Catalog = { presets: [], variables: [] };

/** 换主机后页面重建，那台主机上不一定有这个目标；没有时说清，不当成新增。 */
export function EndpointPage(props: { params: { endpointId: string | null } }): JSX.Element {
  const host = usePageHost();
  const { endpointId } = untracked(() => props.params);
  const known = usePageState("known", () => endpointId === null || endpoints(host).some((entry) => entry.id === endpointId));
  return untracked(known) ? (
    <Editor endpointId={endpointId} />
  ) : (
    <Page title={t("webhookDialogEditTitle")} variant="pushed" tag={<HostTag />}>
      <EmptyState icon="webhook" title={t("appWebhookMissing", { host: host.name() })} />
    </Page>
  );
}

function Editor(props: { endpointId: string | null }): JSX.Element {
  const host = usePageHost();
  const endpointId = untracked(() => props.endpointId);
  const isNew = endpointId === null;
  const original = usePageState<EndpointDraft>("original", () => draftOf(endpoints(host).find((entry) => entry.id === endpointId)));
  const draft = usePageState<EndpointDraft>("draft", () => untracked(original));
  const catalog = usePageState<Catalog>("catalog", () => NO_CATALOG);
  const catalogError = signal<string | null>(null);
  const edits = createEdits(host, { describe: (error) => reasonOf(error, host.name()) });
  const tested = signal<TestReport | null>(null);
  const testing = signal(false);
  const urlTouched = signal(!isNew);

  // 预设与占位符由主机的引擎给出；取不到时仍能按自定义格式填写。
  const loadCatalog = () => {
    catalogError.set(null);
    host.rpc.daemon.webhook.get().then(
      ({ presets, variables }) => catalog.set({ presets, variables }),
      (error) => catalogError.set(reasonOf(error, host.name())),
    );
  };
  // 连上（含重新连上）时还没读到就读。
  effect(() => {
    if (!host.data.readonly() && untracked(catalog).presets.length === 0) untracked(loadCatalog);
  });

  const change = (patch: Partial<EndpointDraft>) => {
    draft.update((all) => ({ ...all, ...patch }));
    tested.set(null);
  };
  const preset = () => catalog().presets.find((entry) => entry.id === draft().preset);
  const urlIssue = () => urlErrorKey(draft().url, draft().allowHttp, draft().preset);
  const dirty = () => !sameSpec(draft(), original());
  const closePage = useClosePage();
  useUnsaved(() => dirty() && !edits.pending(), () => original().name || t("webhookDialogAddTitle"));
  const complete = () => {
    const { name, url, events, signed, signSecret } = draft();
    return name.trim() !== "" && url.trim() !== "" && urlIssue() === null && events.length > 0 && (!signed || signSecret.trim() !== "");
  };

  const save = async () => {
    const spec = specOf(untracked(draft));
    if (await edits.run("save", () => saveEndpoint(host, specOf(untracked(original)), spec))) {
      Haptics.notification("success");
      closePage();
    }
  };
  const test = async () => {
    testing.set(true);
    tested.set(null);
    let report: TestReport;
    try {
      report = testReport(translate, { response: await testEndpoint(host, specOf(untracked(draft))) });
    } catch (error) {
      report = { success: false, text: t("webhookTestFail", { error: reasonOf(error, host.name()) }) };
    }
    testing.set(false);
    tested.set(report);
    Haptics.notification(report.success ? "success" : "error");
  };
  const remove = async () => {
    const { id, name } = untracked(original);
    const answer = await confirm({
      title: t("appWebhookDeleteTitle", { name }),
      message: t("appWebhookDeleteMessage"),
      actions: [{ id: "delete", label: t("webhookRowDelete"), destructive: true }],
    });
    if (answer === null) return;
    if (await edits.run("remove", () => writer(host).removeEndpoint(id))) {
      toast.show({ text: t("appWebhookDeleted", { name }) });
      closePage();
    }
  };

  return (
    <Page
      title={t(isNew ? "webhookDialogAddTitle" : "webhookDialogEditTitle")}
      variant="pushed"
      footer={
        <>
          <If when={edits.error("save")}>{(reason) => <Banner tone="error" title={t("appWebhookSaveFailed")} message={reason()} />}</If>
          <Button block label={t("webhookSaveEndpoint")} busy={edits.busy("save")} disabled={host.data.readonly() || !dirty() || !complete()} onPress={() => void save()} testID="webhook-save" />
        </>
      }
    >
      <OfflineNotice />
      <TargetFields
        draft={draft()}
        catalog={catalog()}
        catalogError={catalogError()}
        onRetryCatalog={loadCatalog}
        preset={preset()}
        urlError={urlTouched() && urlIssue() !== null ? translate(urlIssue() as string) : null}
        onUrlBlur={() => urlTouched.set(true)}
        onChange={change}
      />
      <TriggerFields draft={draft()} onChange={change} />
      <AdvancedFields draft={draft()} preset={preset()} variables={catalog().variables} onChange={change} />
      <Section title={t("webhookRowTest")} footer={t("appWebhookTestHint")}>
        <Row
          title={t("webhookSendTest")}
          icon="send"
          accessory="none"
          busy={testing()}
          description={tested()?.success ? tested()?.text : undefined}
          error={tested()?.success === false ? tested()?.text : null}
          readOnly={host.data.readonly() || draft().url.trim() === "" || urlIssue() !== null}
          onPress={() => void test()}
          testID="webhook-test"
        />
        <If when={!isNew}>
          <Row
            title={t("webhookDeliveryLog")}
            description={healthOf(host, specOf(original())).text}
            icon="history"
            onPress={() => router.push({ name: "webhookLog", endpointId })}
            testID="webhook-endpoint-log"
          />
        </If>
      </Section>
      <If when={!isNew}>
        <Card>
          <Row
            title={t("appWebhookDelete")}
            icon="trash-2"
            tone="destructive"
            accessory="none"
            busy={edits.busy("remove")}
            error={edits.error("remove")}
            readOnly={host.data.readonly()}
            onPress={() => void remove()}
            testID="webhook-delete"
          />
        </Card>
      </If>
    </Page>
  );
}

interface FieldsProps {
  draft: EndpointDraft;
  onChange: (patch: Partial<EndpointDraft>) => void;
}

interface TargetProps extends FieldsProps {
  catalog: Catalog;
  catalogError: string | null;
  onRetryCatalog: () => void;
  preset: WebhookPresetDto | undefined;
  urlError: string | null;
  onUrlBlur: () => void;
}

function TargetFields(props: TargetProps): JSX.Element {
  const host = usePageHost();
  const choosing = signal(false);
  return (
    <>
      <Card>
        <Row
          title={t("webhookFieldPreset")}
          // 预设没读到时只有内部编号，不显示。
          value={props.preset?.label ?? (props.catalog.presets.length === 0 ? undefined : props.draft.preset)}
          accessory="menu"
          error={props.catalogError}
          trailing={
            <If when={props.catalogError}>
              <Button
                size="sm"
                variant="ghost"
                label={t("mobileRetry")}
                disabled={host.data.readonly()}
                onPress={() => props.onRetryCatalog()}
                testID="webhook-preset-retry"
              />
            </If>
          }
          readOnly={props.catalog.presets.length === 0}
          onPress={() => choosing.set(true)}
          testID="webhook-preset"
        />
      </Card>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("webhookFieldPreset")}
        options={props.catalog.presets.map(({ id, label }) => ({ key: id, label }))}
        selected={props.draft.preset}
        onSelect={(preset) => props.onChange({ preset })}
      />
      <Field label={t("webhookFieldName")} value={props.draft.name} onChange={(name) => props.onChange({ name })} placeholder={t("webhookNameRequired")} returnKey="next" testID="webhook-name" />
      <Field
        label={t("webhookFieldUrl")}
        value={props.draft.url}
        onChange={(url) => props.onChange({ url })}
        kind="url"
        placeholder={props.preset?.urlPlaceholder}
        hint={t(urlHintKey(props.draft.preset))}
        error={props.urlError}
        onBlur={props.onUrlBlur}
        clearable
        returnKey="done"
        testID="webhook-url"
      />
    </>
  );
}

function TriggerFields(props: FieldsProps): JSX.Element {
  const host = usePageHost();
  const choosing = signal<"events" | "queue" | null>(null);
  const queues = () => host.data.daemonField("queues") ?? [];
  const close = () => choosing.set(null);
  const queueOptions = () => {
    const ids = ["", ...queues().map((queue) => queue.queueId)];
    if (!ids.includes(props.draft.queueId)) ids.push(props.draft.queueId);
    return ids.map((key) => ({ key, label: queueName(key, queues()) }));
  };
  return (
    <Section title={t("appWebhookWhen")} footer={t("webhookEventsHint")}>
      <Row
        title={t("webhookFieldEvents")}
        description={eventNames(props.draft.events)}
        error={props.draft.events.length === 0 ? t("webhookEventsEmpty") : null}
        accessory="menu"
        onPress={() => choosing.set("events")}
        testID="webhook-events"
      />
      <Row title={t("webhookFieldQueue")} value={queueName(props.draft.queueId, queues())} accessory="menu" onPress={() => choosing.set("queue")} testID="webhook-queue" />
      <SelectSheet
        multiple
        open={choosing() === "events"}
        onClose={close}
        title={t("webhookFieldEvents")}
        options={WEBHOOK_EVENTS.map(({ wire, labelKey }) => ({ key: wire as string, label: translate(labelKey) }))}
        selected={props.draft.events}
        onChange={(events) => props.onChange({ events: [...events] })}
      />
      <SelectSheet
        open={choosing() === "queue"}
        onClose={close}
        title={t("webhookFieldQueue")}
        options={queueOptions()}
        selected={props.draft.queueId}
        onSelect={(queueId) => props.onChange({ queueId })}
      />
    </Section>
  );
}
