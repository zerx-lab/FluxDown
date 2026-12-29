// 由插件抓取的订阅源：选择提供方、填写给插件的配置。主机上没有能提供订阅的插件时不出现。
import type { JSX } from "nsh";
import { signal, untracked, View } from "nsh";
import { t } from "../../i18n";
import { BUILTIN_PROVIDER_ID, type ProviderChoice, providerChoices, validateProviderConfig } from "../../shared/rss";
import { type FeedProviderProps, registerFeedProvider } from "../../shell";
import { daemonField } from "../../store";
import { Card, CommitText, type CommitTextDraft, Field, Row, SelectSheet } from "../../ui";

const labelOf = (choice: ProviderChoice): string =>
  choice.kind === "builtin" ? t("rssProviderBuiltin") : choice.kind === "plugin" ? choice.name : choice.id;

function FeedProvider(props: FeedProviderProps): JSX.Element {
  // 原来的提供方不可用时也一直列着，改选后还能选回来。
  const original = untracked(() => props.providerId);
  const saved = untracked(() => props.saved);
  const choosing = signal(false);
  /** 改选还没有结果：这时输入的配置分不清属于哪个插件，先不让改。 */
  const switching = signal(false);
  const readOnly = () => props.readOnly || switching();
  /** 改选会立即保存，内置抓取不留配置：记下来，选回原来的提供方时还给它。 */
  const configs = new Map<string, string>();
  let draft: CommitTextDraft | undefined;
  const choose = async (providerId: string): Promise<void> => {
    const from = props.providerId;
    if (providerId === from) return;
    // 还没保存的输入也属于原来那个插件，不能在离开页面时保存给新的。
    const typed = draft?.take();
    // 不合法的输入留着只会让选回来也保存不了。
    const kept = typed !== undefined && validateProviderConfig(typed) !== null ? typed : props.providerConfig;
    if (from !== BUILTIN_PROVIDER_ID) configs.set(from, kept);
    // 改选立即生效时，原来那个插件的配置（可能含凭据）不能带给另一个插件。
    const providerConfig = configs.get(providerId) ?? (saved ? "" : props.providerConfig);
    const sent = props.onChange({ providerId, providerConfig });
    if (!sent) return;
    switching.set(true);
    const done = await sent;
    switching.set(false);
    if (!done && typed !== undefined && untracked(() => props.providerId) === from) draft?.put(typed);
  };
  const choices = () => providerChoices(daemonField("plugins") ?? [], original);
  const current = () => choices().find((choice) => choice.id === props.providerId);
  const missing = () => current()?.kind !== "builtin" && current()?.kind !== "plugin";
  const row = () => (
    <Row
      title={t("rssProviderLabel")}
      value={current() === undefined ? props.providerId : labelOf(current()!)}
      description={current()?.kind === "plugin" ? t("rssProviderPluginHint") : undefined}
      error={props.error("providerId") ?? (missing() ? t("rssProviderUnavailable", { id: props.providerId }) : null)}
      accessory="menu"
      readOnly={readOnly()}
      onPress={() => choosing.set(true)}
      testID="rss-provider"
    />
  );
  const config = () => ({
    label: t("rssProviderConfigLabel"),
    kind: "code" as const,
    hint: t("rssProviderConfigHint"),
    placeholder: t("rssProviderConfigPlaceholder"),
    testID: "rss-provider-config",
  });
  return (
    <If when={choices().length > 1 || missing()}>
      {saved ? row() : <Card>{row()}</Card>}
      <If when={props.providerId !== BUILTIN_PROVIDER_ID}>
        {saved ? (
          <CommitText
            {...config()}
            name="providerConfig"
            draftRef={(next) => {
              draft = next;
            }}
            value={props.providerConfig}
            error={props.error("providerConfig")}
            readOnly={readOnly()}
            onSave={(providerConfig) => props.onChange({ providerConfig })}
          />
        ) : (
          <View class="self-stretch">
            <Field
              {...config()}
              value={props.providerConfig}
              error={props.error("providerConfig")}
              readOnly={props.readOnly}
              onChange={(providerConfig) => props.onChange({ providerConfig })}
            />
          </View>
        )}
      </If>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("rssProviderLabel")}
        options={choices().map((choice) => ({ key: choice.id, label: labelOf(choice) }))}
        selected={props.providerId}
        onSelect={(providerId) => void untracked(() => choose(providerId))}
      />
    </If>
  );
}

export function register(): void {
  registerFeedProvider(FeedProvider);
}
