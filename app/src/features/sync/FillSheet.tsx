// 补填凭据：同步来的订阅或 Webhook 缺少没有上云的字段，填好后才在这台主机上建立。
// 填写的内容只留在面板的内存里。
import type { JSX } from "nsh";
import { signal, untracked } from "nsh";
import { t, translate } from "../../i18n";
import { fillErrorField } from "../../shared/settings";
import {
  acceptParams,
  canDeclareUrlNoCredentials,
  credentialValues,
  fillFieldLabel,
  PENDING_ACTION_KEYS,
  type PendingAction,
  prefillInputs,
} from "../../shared/sync";
import { OfflineNotice, type SheetControl, type Sheets, useUnsaved } from "../../shell";
import { Banner, Button, Field, Sheet, TextArea } from "../../ui";
import { accountErrorText } from "../account/form";
import { createEdits, useSync } from "./data";
import { syncKeyName } from "./labels";

export function FillSheet(props: { params: Sheets["syncFill"]; sheet: SheetControl }): JSX.Element {
  const { item } = untracked(() => props.params);
  const fields = item.missingFields ?? [];
  const prefilled = prefillInputs(fields, item.fields);
  const inputs = signal(prefilled);
  const running = signal<PendingAction | null>(null);
  const title = () => syncKeyName(item.key, item.label) ?? item.label;
  useUnsaved(() => running() === null && fields.some((field) => (inputs()[field] ?? "") !== (prefilled[field] ?? "")), title);
  /** 最近一次失败说的是哪个输入框；不属于任何一个时为 null。 */
  const wrong = signal<string | null>(null);
  const { host, pending } = useSync();
  const edits = createEdits(host, {
    open: () => props.sheet.open,
    describe: (error) => {
      const field = fillErrorField(error);
      wrong.set(field !== null && fields.includes(field) ? field : null);
      return accountErrorText(error);
    },
  });
  const failure = () => edits.error("submit");
  const values = () => credentialValues(fields, inputs());

  const submit = async (action: PendingAction) => {
    const filled = untracked(values);
    if (filled === null || untracked(running) !== null) return;
    running.set(action);
    const ok = await edits.run("submit", () => host.rpc.agent.sync.acceptPending(acceptParams(item, action, filled)));
    running.set(null);
    if (!ok) return;
    void pending.reload();
    props.sheet.onClose();
  };

  const errorOf = (field: string) => (wrong() === field ? failure() : null);
  const edit = (field: string) => (text: string) => {
    inputs.update((all) => ({ ...all, [field]: text }));
    edits.clear("submit");
  };
  const blocked = (action: PendingAction) => host.data.readonly() || values() === null || (running() !== null && running() !== action);

  return (
    <Sheet
      {...props.sheet}
      title={title()}
      description={t("appSyncFillDesc", { host: host.name() })}
      footer={
        <>
          <Button
            block
            label={t("appSyncFillAction")}
            busy={running() === "fill"}
            disabled={blocked("fill")}
            onPress={() => void submit("fill")}
            testID="sync-fill-submit"
          />
          <If when={canDeclareUrlNoCredentials(item)}>
            <Button
              block
              variant="secondary"
              label={translate(PENDING_ACTION_KEYS.urlHasNoCredentials)}
              accessibilityHint={t("appSyncUrlSafeHint")}
              busy={running() === "urlHasNoCredentials"}
              disabled={blocked("urlHasNoCredentials")}
              onPress={() => void submit("urlHasNoCredentials")}
              testID="sync-fill-url-safe"
            />
          </If>
        </>
      }
      testID="sync-fill"
    >
      <OfflineNotice />
      <Each of={fields} key={(field) => field}>
        {(field) => (
          <If
            when={field() === "headers"}
            else={
              <Field
                label={fillFieldLabel(item.key, field(), translate)}
                value={inputs()[field()] ?? ""}
                onChange={edit(field())}
                kind={field() === "url" ? "url" : "code"}
                secret={field() !== "url"}
                hint={field() === "url" && canDeclareUrlNoCredentials(item) ? t("appSyncUrlSafeHint") : undefined}
                error={errorOf(field())}
                disabled={running() !== null}
                autoComplete="off"
                testID={`sync-fill-${field()}`}
              />
            }
          >
            <TextArea
              label={fillFieldLabel(item.key, field(), translate)}
              value={inputs()[field()] ?? ""}
              onChange={edit(field())}
              kind="code"
              hint={t("appSyncHeadersHint")}
              error={errorOf(field())}
              disabled={running() !== null}
              testID={`sync-fill-${field()}`}
            />
          </If>
        )}
      </Each>
      <If when={wrong() === null ? failure() : null}>
        {(problem) => <Banner tone="error" title={t("appSyncFillFailed")} message={problem()} />}
      </If>
    </Sheet>
  );
}
