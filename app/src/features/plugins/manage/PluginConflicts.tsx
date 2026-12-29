// 这个插件与别的插件能处理同一链接时：按网站选默认插件，选不了的列出来。
import type { JSX } from "nsh";
import { computed, effect, signal, untracked } from "nsh";
import { t } from "../../../i18n";
import type { PluginDto, PluginSiteDefaultDto } from "../../../shared/protocol";
import { conflictReport, pluginDisplayName, type SiteConflict, siteResolution } from "../../../shared/plugins";
import { reasonOf, toast, usePageHost } from "../../../shell";
import { Row, Section } from "../../../ui";
import { installedPlugins } from "./state";

export function PluginConflicts(props: { plugin: PluginDto }): JSX.Element {
  const host = usePageHost();
  const report = computed(() => conflictReport(installedPlugins(host.data), props.plugin.identity));
  const defaults = signal<readonly PluginSiteDefaultDto[] | null>(null);
  const saving = signal(false);
  const name = (identity: string) => pluginDisplayName(installedPlugins(host.data), identity);

  const load = async () => {
    try {
      defaults.set(await host.rpc.daemon.plugin.siteDefaults());
    } catch {
      // 读不到就当没有记录：让用户能选，比把冲突藏起来好。
      defaults.set([]);
    }
  };
  const scoped = computed(() => report().sites.length > 0);
  effect(() => {
    if (scoped() && !host.data.readonly()) untracked(() => void load());
  });

  // 读到站点默认之前不列网站，免得处理过的闪一下。
  const open = computed(() => {
    const known = defaults();
    if (known === null) return [];
    return report()
      .sites.map((conflict) => ({ conflict, resolution: siteResolution(conflict, known) }))
      .filter(({ resolution }) => resolution.kind !== "confirmed");
  });

  const choose = async (conflict: SiteConflict, identity: string) => {
    if (untracked(saving)) return;
    saving.set(true);
    try {
      await host.rpc.daemon.plugin.setSiteDefault({ site: conflict.site, identity, candidates: conflict.plugins });
    } catch (error) {
      toast.show({ tone: "error", text: t("pluginSiteDefaultSaveFailed", { error: reasonOf(error, host.name()) }) });
    }
    await load();
    saving.set(false);
  };

  const others = () => report().unscoped.length + report().pending.length + (props.plugin.devMode ? report().duplicates.length : 0);

  return (
    <>
      <Each of={open()} key={({ conflict }) => conflict.site}>
        {(entry) => (
          <Section
            title={t("pluginAskDefault", { site: entry().conflict.site, count: entry().conflict.plugins.length })}
            description={t("pluginAskHint")}
            testID={`plugin-conflict-${entry().conflict.site}`}
          >
            <Each of={entry().conflict.plugins} key={(identity) => identity}>
              {(identity) => {
                const automatic = () => {
                  const resolution = entry().resolution;
                  return resolution.kind === "automatic" && resolution.identity === identity();
                };
                return (
                  <Row
                    title={name(identity())}
                    description={automatic() ? t("pluginSiteDefaultAutomatic") : undefined}
                    accessory={automatic() ? "check" : "none"}
                    onPress={() => void choose(untracked(() => entry().conflict), untracked(identity))}
                    readOnly={host.data.readonly() || saving()}
                    testID={`plugin-default-${entry().conflict.site}-${identity()}`}
                  />
                );
              }}
            </Each>
          </Section>
        )}
      </Each>
      <If when={others() > 0}>
        <Section title={t("pluginResolverConflictsHeading")} testID="plugin-conflicts">
          <Each of={report().unscoped} key={(pair) => JSON.stringify([pair.owner, pair.pattern, pair.other, pair.otherPattern])}>
            {(pair) => (
              <Row
                title={t("pluginResolverConflictPair", { first: name(pair().owner), second: name(pair().other) })}
                description={t("pluginResolverConflictAnyHint")}
              />
            )}
          </Each>
          <Each of={report().pending} key={(pair) => JSON.stringify([pair.owner, pair.pattern, pair.other, pair.otherPattern])}>
            {(pair) => (
              <Row
                title={t("pluginResolverConflictPair", { first: name(pair().owner), second: name(pair().other) })}
                description={t("pluginResolverUrlPendingHint")}
              />
            )}
          </Each>
          <If when={props.plugin.devMode}>
            <Each of={report().duplicates} key={(pair) => JSON.stringify([pair.pattern, pair.otherPattern])}>
              {(pair) => <Row title={`${pair().pattern} = ${pair().otherPattern}`} description={t("pluginResolverConflictDuplicates")} />}
            </Each>
          </If>
        </Section>
      </If>
    </>
  );
}
