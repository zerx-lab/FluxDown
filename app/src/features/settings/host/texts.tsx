// 文字设置：离开输入框才保存，不合法时在行内说明、不写入；代理地址里的账号密码不显示。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../../i18n";
import { isValidTaskProxyUrl } from "../../../shared/downloads";
import { displayEndpoint } from "../../../shared/settings";
import { type PageDraft, usePageDraft, usePageHost, usePageState } from "../../../shell";
import { Field, type FieldKind, IconButton } from "../../../ui";
import { SettingItem } from "../app/focus";
import type { SettingRowProps } from "../services/rows";
import { saveError } from "../services/text";
import { useSaver } from "./saver";

interface TextRule {
  name: string;
  title: string;
  /** 不能保存的原因；空串也会传进来。 */
  check?: (value: string) => string | null;
  /** 已保存的值怎样显示，缺省原样。 */
  show?: (stored: string) => string;
}

export interface TextDraft {
  shown: () => string;
  issue: () => string | null;
  change: (value: string) => void;
  commit: () => void;
  discard: () => void;
}

/** 一个文字键还没保存的输入。通常直接用 `CheckedText`；要从外面丢掉输入时，配合 `CheckedTextBox` 使用。 */
export function useTextDraft(rule: TextRule): TextDraft {
  const { settings } = usePageHost();
  const saver = useSaver();
  const issue = usePageState<string | null>(`issue:${rule.name}`, () => null);
  const stored = () => {
    const value = settings.text(rule.name);
    return rule.show ? rule.show(value) : value;
  };
  const draft = usePageDraft<string>(`draft:${rule.name}`, (value, leaving) => {
    const typed = value.trim();
    if (typed === untracked(stored)) return;
    const reason = untracked(() => rule.check?.(typed) ?? null);
    if (reason === null) {
      void saver.set(rule.name, rule.title, typed);
    } else if (leaving) {
      saver.tell(rule.title, reason);
    } else {
      // 不合法的输入留在框里等用户改。
      draft.set(value);
      issue.set(reason);
    }
  });
  return {
    shown: () => draft.value() ?? stored(),
    issue: () => (draft.value() === undefined ? null : issue()),
    change: (value) => {
      issue.set(null);
      draft.set(value);
    },
    commit: () => draft.commit(),
    discard: () => {
      issue.set(null);
      draft.discard();
    },
  };
}

export interface CheckedTextBoxProps extends SettingRowProps {
  draft: TextDraft;
  kind?: FieldKind;
  placeholder?: string;
}

export function CheckedTextBox(props: CheckedTextBoxProps): JSX.Element {
  const host = usePageHost();
  return (
    <SettingItem id={props.name}>
      <View class="px-4 py-3">
        <Field
          label={props.title}
          hint={props.description}
          kind={props.kind}
          placeholder={props.placeholder}
          value={props.draft.shown()}
          error={props.draft.issue() ?? saveError(host, props.name)}
          disabled={props.disabled}
          readOnly={host.data.readonly()}
          onChange={(value) => props.draft.change(value)}
          returnKey="done"
          onSubmit={() => props.draft.commit()}
          onBlur={() => props.draft.commit()}
          testID={`setting-${props.name}`}
        />
      </View>
    </SettingItem>
  );
}

export interface CheckedTextProps extends Omit<CheckedTextBoxProps, "draft">, TextRule {}

export function CheckedText(props: CheckedTextProps): JSX.Element {
  const draft = useTextDraft(props);
  return <CheckedTextBox {...props} draft={draft} />;
}

/** 一个密码键还没保存的输入；空的不写入。配合 `SecretText` 使用。 */
export function useSecretDraft(name: string, title: string): PageDraft<string> {
  const saver = useSaver();
  return usePageDraft<string>(`draft:${name}`, (value) => {
    if (value !== "") void saver.set(name, title, value);
  });
}

/** 已保存的密码不放进输入框，只能替换或清除。 */
export function SecretText(props: SettingRowProps & { draft: PageDraft<string> }): JSX.Element {
  const host = usePageHost();
  const { settings } = host;
  const saver = useSaver();
  const saved = () => settings.text(props.name) !== "";
  const typed = () => props.draft.value() ?? "";
  return (
    <SettingItem id={props.name}>
      <View class="px-4 py-3">
        <Field
          label={props.title}
          secret
          autoComplete="off"
          placeholder={saved() ? t("appHostSetPasswordSaved") : t("proxyPasswordPlaceholder")}
          value={typed()}
          error={saveError(host, props.name)}
          readOnly={host.data.readonly()}
          onChange={(value) => props.draft.set(value)}
          returnKey="done"
          onSubmit={() => props.draft.commit()}
          onBlur={() => props.draft.commit()}
          trailing={
            <If when={saved() && typed() === "" && !host.data.readonly()}>
              <IconButton
                icon="x"
                tone="muted"
                label={t("appHostSetPasswordClear")}
                onPress={() => void saver.set(props.name, props.title, "")}
                testID={`clear-${props.name}`}
              />
            </If>
          }
          testID={`setting-${props.name}`}
        />
      </View>
    </SettingItem>
  );
}

/** 地址里带账号时显示的说明；没有时为 undefined。 */
export const hiddenLogin = (url: string): string | undefined =>
  displayEndpoint(url) === url.trim().replace(/\/+$/, "") ? undefined : t("appHostSetLoginHidden");

/** 某个协议单独使用的代理；留空跟随全局。 */
export function ProtocolProxy(props: SettingRowProps): JSX.Element {
  const { settings } = usePageHost();
  return (
    <CheckedText
      name={props.name}
      title={props.title}
      description={[props.description, hiddenLogin(settings.text(props.name))].filter(Boolean).join("\n") || undefined}
      kind="url"
      placeholder={t("appHostSetFollowGlobal")}
      show={displayEndpoint}
      check={(value) => (isValidTaskProxyUrl(value) ? null : t("proxyRuleErrProxy", { detail: displayEndpoint(value) }))}
    />
  );
}
