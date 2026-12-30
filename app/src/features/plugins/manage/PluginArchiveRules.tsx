// 声明了分类规则库的插件：规则库状态与手动检查更新。
import type { JSX } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { native } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import type { PluginArchiveRulesDto, PluginDto } from "../../../shared/protocol";
import { reasonOf, toast, usePageActive, usePageHost } from "../../../shell";
import { Button, Row, Section, Text } from "../../../ui";

const when = (ms: number) => fmt.dateTime(Math.floor(ms / 1000));

export function PluginArchiveRules(props: { plugin: PluginDto }): JSX.Element {
  const host = usePageHost();
  const active = usePageActive();
  const identity = untracked(() => props.plugin.identity);
  const status = signal<PluginArchiveRulesDto | null>(null);
  const busy = signal(false);
  /** 读状态或检查更新的结果；读成功不用说。 */
  const outcome = signal<{ failed: boolean; text: string } | null>(null);
  let latest = 0;

  const load = async (refresh: boolean) => {
    const mine = ++latest;
    busy.set(true);
    outcome.set(null);
    try {
      const next = await host.rpc.daemon.plugin.archiveRules({ identity, refresh });
      if (mine !== latest) return;
      status.set(next);
      if (refresh) outcome.set({ failed: false, text: untracked(() => t("pluginArchiveRulesRefreshSuccess")) });
    } catch (error) {
      if (mine !== latest) return;
      const key = refresh ? "pluginOpUpdateFailed" : "appPluginArchiveRulesReadFailed";
      outcome.set({ failed: true, text: untracked(() => t(key, { message: reasonOf(error, host.name()) })) });
    } finally {
      if (mine === latest) busy.set(false);
    }
  };
  effect(() => {
    // 启停之后规则库跟着变。
    void props.plugin.enabled;
    if (active() && !host.data.readonly()) untracked(() => void load(false));
  });

  const copy = async (key: string) => {
    await native.clipboard.write({ text: key });
    toast.show({ text: t("pluginArchiveRulesCopied") });
  };

  return (
    <Section title={t("pluginArchiveRulesTitle")} testID="plugin-archive-rules">
      <If when={status()}>
        {(rules) => (
          <View class="self-stretch">
            <Row title={t("pluginArchiveRulesSequence")} value={String(rules().sequence)} separator={false} />
            <Row title={t("pluginArchiveRulesCount")} value={String(rules().ruleCount)} />
            <If when={rules().lastCheckedAt !== null}>
              <Row title={t("pluginArchiveRulesLastChecked")} value={when(rules().lastCheckedAt ?? 0)} />
            </If>
            <If when={rules().lastUpdatedAt !== null}>
              <Row title={t("pluginArchiveRulesLastUpdated")} value={when(rules().lastUpdatedAt ?? 0)} />
            </If>
            <If when={rules().lastError}>{(reason) => <Row title={t("pluginArchiveRulesError")} description={reason()} />}</If>
            <Row title={t("pluginArchiveRulesUpdateUrl")} description={rules().updateUrl ?? t("pluginArchiveRulesNone")} />
            <Row
              title={t("pluginArchiveRulesAutomatic")}
              value={t(rules().automaticUpdates ? "pluginArchiveRulesEnabled" : "pluginArchiveRulesDisabled")}
            />
            <Row
              title={t("pluginArchiveRulesPublicKey")}
              description={rules().publicKey}
              accessory="copy"
              onPress={() => void copy(untracked(() => rules().publicKey))}
            />
          </View>
        )}
      </If>
      <View class="gap-2 px-4 py-3">
        <Button
          variant="tonal"
          block
          label={t("pluginArchiveRulesRefresh")}
          busy={busy()}
          disabled={!props.plugin.enabled || host.data.readonly()}
          onPress={() => void load(true)}
          testID="plugin-archive-refresh"
        />
        <If when={outcome()}>
          {(result) => (
            <Text variant="meta" tone={result().failed ? "destructive" : "muted"}>
              {result().text}
            </Text>
          )}
        </If>
      </View>
    </Section>
  );
}
