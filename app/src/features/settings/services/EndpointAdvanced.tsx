// 推送目标的高级选项：请求头、消息模板、签名、明文 HTTP 与代理，以及最终请求的预览。
import type { InputRef, JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../../i18n";
import type { WebhookPresetDto } from "../../../shared/protocol";
import { generateSecret, previewRequest, WEBHOOK_EVENTS } from "../../../shared/webhooks";
import { ActionMenu, Button, Card, Disclosure, Field, IconButton, Row, TextArea } from "../../../ui";
import type { EndpointDraft } from "./EndpointPage";
import { copySecret } from "./gateway";
import { Payload } from "./WebhookLogPage";

export interface HeaderRow {
  key: string;
  name: string;
  value: string;
}

let headerSeq = 0;

export const blankHeader = (name = "", value = ""): HeaderRow => {
  headerSeq += 1;
  return { key: String(headerSeq), name, value };
};

/** 没有名称的行不算。 */
export const headersOf = (rows: readonly HeaderRow[]): Record<string, string> =>
  Object.fromEntries(rows.map(({ name, value }) => [name.trim(), value]).filter(([name]) => name !== ""));

interface AdvancedProps {
  draft: EndpointDraft;
  preset: WebhookPresetDto | undefined;
  variables: readonly string[];
  onChange: (patch: Partial<EndpointDraft>) => void;
}

const used = ({ headers, bodyTemplate, signed, allowHttp, useProxy }: EndpointDraft): number =>
  [headers.length > 0, bodyTemplate !== "", signed, allowHttp, useProxy].filter(Boolean).length;

export function AdvancedFields(props: AdvancedProps): JSX.Element {
  const open = signal(untracked(() => used(props.draft)) > 0);
  const summary = () => (used(props.draft) === 0 ? undefined : t("appWebhookAdvancedUsed", { n: used(props.draft) }));
  const preview = () =>
    previewRequest({
      url: props.draft.url,
      firstEvent: WEBHOOK_EVENTS.find((event) => props.draft.events.includes(event.wire))?.wire,
      signEnabled: props.draft.signed,
      template: props.draft.bodyTemplate,
      preset: props.preset,
    });
  return (
    <Disclosure title={t("appWebhookAdvanced")} summary={summary()} open={open()} onOpenChange={(next) => open.set(next)} testID="webhook-advanced">
      <View class="gap-6 pt-2">
        <Card>
          <Row
            title={t("webhookFieldAllowHttp")}
            description={t("webhookAllowHttpDesc")}
            toggle={{ checked: props.draft.allowHttp, onChange: (allowHttp) => props.onChange({ allowHttp }) }}
            testID="webhook-allow-http"
          />
          <Row
            title={t("webhookFieldUseProxy")}
            description={t("webhookUseProxyDesc")}
            toggle={{ checked: props.draft.useProxy, onChange: (useProxy) => props.onChange({ useProxy }) }}
            testID="webhook-proxy"
          />
          <Row
            title={t("webhookFieldSign")}
            description={t("webhookSignDesc")}
            toggle={{
              checked: props.draft.signed,
              onChange: (signed) => props.onChange({ signed, signSecret: untracked(() => props.draft.signSecret) || generateSecret() }),
            }}
            testID="webhook-sign"
          />
        </Card>
        <If when={props.draft.signed}>
          <Field
            label={t("appWebhookSecret")}
            value={props.draft.signSecret}
            onChange={(signSecret) => props.onChange({ signSecret })}
            kind="code"
            secret
            error={props.draft.signSecret.trim() === "" ? t("appWebhookSecretEmpty") : null}
            testID="webhook-secret"
          />
          <View class="flex-row flex-wrap gap-2">
            <Button size="sm" variant="secondary" icon="copy" label={t("webhookCopy")} onPress={() => void copySecret(untracked(() => props.draft.signSecret))} testID="webhook-secret-copy" />
            <Button size="sm" variant="secondary" icon="shuffle" label={t("webhookRegenerate")} onPress={() => props.onChange({ signSecret: generateSecret() })} />
          </View>
        </If>
        <HeaderFields rows={props.draft.headers} onChange={(headers) => props.onChange({ headers })} />
        <TemplateField draft={props.draft} variables={props.variables} onChange={props.onChange} />
        <Payload title={t("webhookPreviewTitle")} text={preview()} />
      </View>
    </Disclosure>
  );
}

function HeaderFields(props: { rows: readonly HeaderRow[]; onChange: (rows: readonly HeaderRow[]) => void }): JSX.Element {
  const patch = (key: string, change: Partial<HeaderRow>) =>
    props.onChange(untracked(() => props.rows).map((row) => (row.key === key ? { ...row, ...change } : row)));
  return (
    <View class="gap-4">
      <Each of={props.rows} key={(row) => row.key}>
        {(row, index) => (
          <View class="gap-2">
            <Field
              label={`${t("webhookFieldHeaders")} ${index() + 1}`}
              value={row().name}
              onChange={(name) => patch(row().key, { name })}
              kind="code"
              placeholder={t("webhookHeaderName")}
              trailing={
                <IconButton
                  icon="x"
                  label={t("appWebhookHeaderRemove", { n: index() + 1 })}
                  onPress={() => props.onChange(untracked(() => props.rows).filter((entry) => entry.key !== row().key))}
                />
              }
              testID={`webhook-header-name:${index()}`}
            />
            <Field
              label={t("webhookHeaderValue")}
              hideLabel
              value={row().value}
              onChange={(value) => patch(row().key, { value })}
              kind="code"
              secret
              placeholder={t("webhookHeaderValue")}
              testID={`webhook-header-value:${index()}`}
            />
          </View>
        )}
      </Each>
      <Button size="sm" variant="secondary" icon="plus" label={t("webhookAddHeader")} onPress={() => props.onChange([...untracked(() => props.rows), blankHeader()])} testID="webhook-header-add" />
    </View>
  );
}

function TemplateField(props: Omit<AdvancedProps, "preset">): JSX.Element {
  let input: InputRef | undefined;
  return (
    <View class="gap-2">
      <TextArea
        label={t("webhookFieldTemplate")}
        value={props.draft.bodyTemplate}
        onChange={(bodyTemplate) => props.onChange({ bodyTemplate })}
        kind="code"
        rows={4}
        placeholder={t("webhookTemplatePlaceholder")}
        hint={t("webhookTemplateHint")}
        ref={(node) => {
          input = node;
        }}
        testID="webhook-template"
      />
      <If when={props.variables.length > 0}>
        <ActionMenu
          align="start"
          trigger={<Button size="sm" variant="secondary" icon="braces" label={t("appWebhookInsert")} />}
          items={props.variables.map((variable) => ({ id: variable, label: variable, onSelect: () => input?.insertText(variable) }))}
        />
      </If>
    </View>
  );
}
