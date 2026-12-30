// 设置 › 插件 › 站点默认插件：多个插件命中同一网站时记住的选择。`automatic` 条目是无人值守下载自动选的，
// 普通下载仍会询问，可在这里确认。进入页面、插件表变化、每次改动后重新读取。
import type { JSX } from "nsh";
import { batch, computed, effect, signal, untracked, View } from "nsh";
import { t } from "../../../i18n";
import { pluginDisplayName } from "../../../shared/plugins";
import type { PluginSiteDefaultDto } from "../../../shared/protocol";
import { OfflineNotice, toast, usePageActive, usePageHost, usePageState } from "../../../shell";
import { Banner, EmptyState, Page, Row, Section, Sheet, Spinner, Text } from "../../../ui";
import { pluginFailureText } from "../manage/errors";
import { installedPlugins } from "../manage/state";

export function SitesPage(): JSX.Element {
  const host = usePageHost();
  const active = usePageActive();
  const entries = signal<readonly PluginSiteDefaultDto[] | null>(null);
  const error = signal<string | null>(null);
  const saving = signal<string | null>(null);
  /** 选择面板是哪个网站的；关闭后留到退场结束，免得标题和选项先消失。 */
  const editing = usePageState<string | null>("site", () => null);
  const open = usePageState("site-open", () => false);
  const plugins = () => installedPlugins(host.data);
  const nameOf = (identity: string) => pluginDisplayName(plugins(), identity);
  let generation = 0;

  const refresh = async () => {
    const mine = ++generation;
    try {
      const next = await host.rpc.daemon.plugin.siteDefaults();
      if (mine !== generation) return;
      entries.set(next);
      error.set(null);
    } catch (failure) {
      if (mine === generation) error.set(untracked(() => pluginFailureText(failure, host.name())));
    }
  };
  effect(() => {
    plugins();
    if (active() && !host.data.readonly()) untracked(() => void refresh());
  });

  const save = async (site: string, identity: string | null) => {
    if (untracked(saving) !== null) return;
    saving.set(site);
    try {
      await host.rpc.daemon.plugin.setSiteDefault({ site, identity });
    } catch (failure) {
      const reason = untracked(() => pluginFailureText(failure, host.name()));
      toast.show({ text: t("pluginSiteDefaultSaveFailed", { error: reason }), tone: "error" });
    }
    await refresh();
    saving.set(null);
  };
  const live = computed(() => entries()?.find((entry) => entry.site === editing()));
  /** 移除后重读可能赶在退场结束前回来：面板继续显示最后那一条。 */
  const current = computed<PluginSiteDefaultDto | undefined>((last) => live() ?? (last?.site === editing() ? last : undefined));

  return (
    <Page title={t("pluginSiteDefaultsTitle")} variant="pushed">
      <OfflineNotice />
      <View class="gap-1 self-stretch">
        <Text variant="meta" tone="muted">
          {t("appPluginSitesHost", { host: host.name() })}
        </Text>
        <Text variant="meta" tone="muted">
          {t("pluginSiteDefaultsDesc")}
        </Text>
      </View>
      <If when={error()}>
        {(message) => (
          <Banner
            tone="error"
            title={message()}
            actions={[{ label: t("mobileRetry"), onPress: () => void refresh(), disabled: host.data.readonly() }]}
          />
        )}
      </If>
      <If when={entries() === null && error() === null && !host.data.readonly()}>
        <View class="flex-row items-center justify-center gap-2 py-4">
          <Spinner tone="muted" />
          <Text tone="muted">{t("pluginCommonLoading")}</Text>
        </View>
      </If>
      <If when={entries()?.length === 0}>
        <EmptyState icon="globe" title={t("pluginSiteDefaultsEmpty")} />
      </If>
      <If when={(entries()?.length ?? 0) > 0}>
        <Section>
          <Each of={entries() ?? []} key={(entry) => entry.site}>
            {(entry) => (
              <Row
                title={entry().site}
                titleLines={2}
                value={nameOf(entry().identity)}
                description={entry().automatic ? t("pluginSiteDefaultAutomatic") : undefined}
                accessory="menu"
                busy={saving() === entry().site}
                disabled={saving() !== null}
                onPress={() =>
                  batch(() => {
                    editing.set(entry().site);
                    open.set(true);
                  })
                }
                testID={`site-${entry().site}`}
              />
            )}
          </Each>
        </Section>
      </If>

      <Sheet
        open={open() && live() !== undefined}
        onClose={() => open.set(false)}
        onExited={() => editing.set(null)}
        title={editing() ?? ""}
        padded={false}
        testID="site-sheet"
      >
        <Each of={current()?.candidates ?? []} key={(identity) => identity}>
          {(identity) => (
            <Row
              title={nameOf(identity())}
              accessory={identity() === current()?.identity ? "check" : "none"}
              readOnly={host.data.readonly() || saving() !== null}
              onPress={() => {
                const entry = untracked(current);
                open.set(false);
                if (entry !== undefined && identity() !== entry.identity) void save(entry.site, identity());
              }}
              testID={`site-candidate-${identity()}`}
            />
          )}
        </Each>
        <If when={current()?.automatic}>
          <Row
            title={t("pluginSiteDefaultConfirm")}
            description={t("pluginSiteDefaultAutomaticHint")}
            tone="primary"
            icon="check"
            accessory="none"
            readOnly={host.data.readonly() || saving() !== null}
            onPress={() => {
              const entry = untracked(current);
              open.set(false);
              if (entry !== undefined) void save(entry.site, entry.identity);
            }}
            testID="site-confirm"
          />
        </If>
        <Row
          title={t("pluginSiteDefaultRemove")}
          tone="destructive"
          icon="trash-2"
          accessory="none"
          readOnly={host.data.readonly() || saving() !== null}
          onPress={() => {
            const site = untracked(editing);
            open.set(false);
            if (site !== null) void save(site, null);
          }}
          testID="site-remove"
        />
      </Sheet>
    </Page>
  );
}