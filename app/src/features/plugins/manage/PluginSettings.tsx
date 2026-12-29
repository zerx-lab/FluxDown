// 插件声明的设置：逐项立即保存。不合法的不提交、留在框里等改；主机拒绝时恢复原值并写明原因。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { BridgeError, native } from "../../../bridge";
import { toRpcError } from "../../../bridge/error";
import { language, t } from "../../../i18n";
import type { PluginDto, SettingFieldDto } from "../../../shared/protocol";
import { type FieldError, initialFieldValue, localizedSettingField, rangeHint, submitValue, validateField } from "../../../shared/plugins";
import { RpcError } from "../../../shared/reducer";
import { FolderRow, reasonOf, toast, usePageDraft, usePageHost, usePageState } from "../../../shell";
import { Button, Field, IconButton, Row, Section, SelectSheet, TextArea } from "../../../ui";

/** 主机接受后、推送到达之前，界面继续显示新值的时间。 */
const CONFIRM_MS = 2000;

function errorText(error: FieldError): string {
  switch (error.kind) {
    case "required":
      return t("pluginErrRequired");
    case "number":
      return t("pluginErrNumber");
    case "min":
      return t("pluginErrMin", { min: error.min });
    case "max":
      return t("pluginErrMax", { max: error.max });
    case "select":
      return t("pluginErrSelect");
    case "server":
      return error.message;
  }
}

const without = <T,>(record: Readonly<Record<string, T>>, key: string): Record<string, T> =>
  Object.fromEntries(Object.entries(record).filter(([name]) => name !== key));

interface Saver {
  /** 行上该显示的值：正在保存的新值，否则主机上的。 */
  value: (field: SettingFieldDto) => string;
  error: (key: string) => string | null;
  clear: (key: string) => void;
  busy: (key: string) => boolean;
  /**
   * 校验并保存一项。没通过本地校验时返回 false，什么也不发。
   * `leaving`：界面已经看不见，没保存的原因用提示条说。
   */
  save: (field: SettingFieldDto, raw: string, leaving?: boolean) => boolean;
}

function useSaver(plugin: () => PluginDto): Saver {
  const host = usePageHost();
  const identity = untracked(() => plugin().identity);
  const pending = signal<Readonly<Record<string, string>>>({});
  const errors = usePageState<Readonly<Record<string, FieldError>>>("plugin-setting-errors", () => ({}));
  const value = (field: SettingFieldDto) => pending()[field.key] ?? initialFieldValue(field, plugin().settingsValues);
  const tell = (field: SettingFieldDto, reason: string) =>
    toast.show({ tone: "error", text: t("appHostSetLeftUnsaved", { host: host.name(), name: titleOf(field), reason }) });
  const refuse = (field: SettingFieldDto, error: FieldError, leaving: boolean) => {
    if (leaving) tell(field, errorText(error));
    else errors.update((all) => ({ ...all, [field.key]: error }));
  };

  const submit = async (field: SettingFieldDto, raw: string, leaving: boolean) => {
    const { key } = field;
    pending.update((all) => ({ ...all, [key]: raw }));
    // 期间又改了一次时，留着后一次的值。
    const drop = () => {
      if (untracked(pending)[key] === raw) pending.update((all) => without(all, key));
    };
    try {
      await host.rpc.daemon.plugin.updateSettings({ identity, entries: { [key]: raw } });
      setTimeout(drop, CONFIRM_MS);
    } catch (error) {
      drop();
      const failure = error instanceof BridgeError ? toRpcError(error, "") : error;
      // 主机指明是别的项出错时记在那一项上。
      const named = failure instanceof RpcError ? failure.field : undefined;
      const target = untracked(() => plugin().settings.find((entry) => entry.key === named)) ?? field;
      const reason = reasonOf(error, host.name());
      if (leaving) tell(target, reason);
      else refuse(target, { kind: "server", message: t("pluginSettingsSaveFailed", { message: reason }) }, false);
    }
  };

  return {
    value,
    error: (key) => {
      const error = errors()[key];
      return error === undefined ? null : errorText(error);
    },
    clear: (key) => errors.update((all) => without(all, key)),
    busy: (key) => key in pending(),
    save: (field, raw, leaving = false) => {
      errors.update((all) => without(all, field.key));
      const invalid = validateField(field, raw);
      if (invalid !== null) {
        refuse(field, invalid, leaving);
        return false;
      }
      // 主机不接受的空值不发：清空后离开就回到已保存的值。
      const next = submitValue(field, raw);
      if (next !== null && next !== untracked(() => value(field))) void submit(field, next, leaving);
      return true;
    },
  };
}

const titleOf = (field: SettingFieldDto): string => localizedSettingField(field, language()).title || field.key;

/** `plugin` 是已加载、有声明式设置的插件。 */
export function PluginSettings(props: { plugin: PluginDto }): JSX.Element {
  const saver = useSaver(() => props.plugin);
  return (
    <Section title={t("pluginSettingsTooltip")} testID="plugin-settings">
      <Each of={props.plugin.settings} key={(field) => field.key}>
        {(field, index) => <SettingRow field={field()} saver={saver} first={index() === 0} />}
      </Each>
    </Section>
  );
}

function SettingRow(props: { field: SettingFieldDto; saver: Saver; first: boolean }): JSX.Element {
  const widget = untracked(() => props.field.widget);
  return (
    <View class="self-stretch">
      {widget === "toggle" ? (
        <ToggleField {...props} />
      ) : widget === "select" ? (
        <SelectField {...props} />
      ) : widget === "folder" ? (
        <FolderField {...props} />
      ) : (
        <TextField {...props} />
      )}
      <If when={props.field.helperScript}>{(script) => <Helper field={props.field} script={script()} />}</If>
    </View>
  );
}

interface FieldProps {
  field: SettingFieldDto;
  saver: Saver;
  first: boolean;
}

const shownField = (field: SettingFieldDto) => localizedSettingField(field, language());

function ToggleField(props: FieldProps): JSX.Element {
  const host = usePageHost();
  return (
    <Row
      title={titleOf(props.field)}
      description={shownField(props.field).description || undefined}
      toggle={{
        checked: props.saver.value(props.field) === "true",
        onChange: (on) => void props.saver.save(props.field, on ? "true" : "false"),
      }}
      error={props.saver.error(props.field.key)}
      readOnly={host.data.readonly()}
      testID={`setting-${props.field.key}`}
    />
  );
}

function SelectField(props: FieldProps): JSX.Element {
  const host = usePageHost();
  const choosing = signal(false);
  const shown = () => shownField(props.field);
  const value = () => props.saver.value(props.field);
  const options = () => shown().options.map((option) => ({ key: option.value, label: option.label }));
  return (
    <>
      <Row
        title={titleOf(props.field)}
        description={shown().description || undefined}
        value={options().find((option) => option.key === value())?.label ?? (value() || t("pluginSelectPlaceholder"))}
        accessory="menu"
        onPress={() => choosing.set(true)}
        error={props.saver.error(props.field.key)}
        readOnly={host.data.readonly()}
        testID={`setting-${props.field.key}`}
      />
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={titleOf(props.field)}
        options={options()}
        selected={value()}
        onSelect={(next) => void props.saver.save(props.field, next)}
      />
    </>
  );
}

function FolderField(props: FieldProps): JSX.Element {
  const host = usePageHost();
  return (
    <FolderRow
      title={titleOf(props.field)}
      value={props.saver.value(props.field)}
      inherit={props.field.required ? undefined : t("setValueUnset")}
      host={host}
      readOnly={host.data.readonly()}
      error={props.saver.error(props.field.key)}
      onChange={(path) => void props.saver.save(props.field, path)}
      testID={`setting-${props.field.key}`}
    />
  );
}

/** 单行、数字、密码与多行。已保存的密码不放进输入框，只能替换或清除。 */
function TextField(props: FieldProps): JSX.Element {
  const host = usePageHost();
  const widget = untracked(() => props.field.widget);
  const secret = widget === "password";
  const numeric = () => widget === "number" || props.field.type === "number";
  const saved = () => secret && props.saver.value(props.field) !== "";
  const draft = usePageDraft<string>(`plugin-setting:${untracked(() => props.field.key)}`, (typed, leaving) => {
    // 多行与密码原样保存；密码框留空是不改。
    const next = secret || widget === "textarea" ? typed : typed.trim();
    if (secret && next === "") return;
    if (!props.saver.save(props.field, next, leaving) && !leaving) draft.set(typed);
  });
  const value = () => draft.value() ?? (secret ? "" : props.saver.value(props.field));
  const placeholder = () => {
    if (secret) return saved() ? t("appHostSetPasswordSaved") : undefined;
    if (numeric()) return rangeHint(props.field) ?? undefined;
    return props.field.default ?? undefined;
  };
  const change = (next: string) => {
    props.saver.clear(props.field.key);
    draft.set(next);
  };
  return (
    <View class="px-4 py-3">
      <If
        when={widget === "textarea"}
        else={
          <Field
            label={titleOf(props.field)}
            hint={shownField(props.field).description || undefined}
            value={value()}
            placeholder={placeholder()}
            kind={numeric() ? "decimal" : "text"}
            secret={secret}
            autoComplete={secret ? "off" : undefined}
            error={props.saver.error(props.field.key)}
            readOnly={host.data.readonly()}
            returnKey="done"
            onChange={change}
            onSubmit={() => draft.commit()}
            onBlur={() => draft.commit()}
            trailing={
              <If when={saved() && !props.field.required && submitValue(props.field, "") !== null && value() === "" && !host.data.readonly()}>
                <IconButton
                  icon="x"
                  tone="muted"
                  label={t("appHostSetPasswordClear")}
                  onPress={() => void props.saver.save(props.field, "")}
                  testID={`clear-${props.field.key}`}
                />
              </If>
            }
            testID={`setting-${props.field.key}`}
          />
        }
      >
        <TextArea
          label={titleOf(props.field)}
          hint={shownField(props.field).description || undefined}
          value={value()}
          placeholder={placeholder()}
          error={props.saver.error(props.field.key)}
          readOnly={host.data.readonly()}
          onChange={change}
          onBlur={() => draft.commit()}
          testID={`setting-${props.field.key}`}
        />
      </If>
    </View>
  );
}

/** 插件给的取值脚本：只复制，从不执行。 */
function Helper(props: { field: SettingFieldDto; script: string }): JSX.Element {
  const copy = async () => {
    await native.clipboard.write({ text: untracked(() => props.script) });
    toast.show({ text: t("pluginHelperScriptCopied") });
  };
  return (
    <View class="items-start px-4 pb-3">
      <Button
        variant="secondary"
        size="sm"
        icon="copy"
        label={shownField(props.field).helperLabel || t("pluginCopyHelperScript")}
        onPress={() => void copy()}
        testID={`helper-${props.field.key}`}
      />
    </View>
  );
}
