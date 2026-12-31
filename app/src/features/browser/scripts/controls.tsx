// 插件页面脚本的开关：浏览器设置里的列表与插件页共用。开启前说清它在哪些网站运行、能做什么。
import type { JSX } from "nsh";
import { effect, signal, untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../../bridge";
import { t } from "../../../i18n";
import type { PluginDto } from "../../../shared/protocol";
import { appVisible, confirm, reasonOf, usePageActive } from "../../../shell";
import { session } from "../../../store";
import { Row, Section } from "../../../ui";
import { pageScriptSites, pluginName, pluginState } from "../../plugins/manage/state";
import { SettingItem } from "../../settings/app/focus";
import { Problem } from "../../settings/app/rows";
import { syncExtensions } from "../extensions";
import { browserFeatures, refreshFeatures } from "../webview";
import { onLocal } from "./local";
import { approve, hasConsent, loadConsents, revoke } from "./sync";

export const PAGE_SCRIPTS = "browser_page_scripts";

const sitesOf = (plugin: PluginDto): string => [...new Set(pageScriptSites(plugin))].join("\n");

async function change(plugin: PluginDto, on: boolean): Promise<void> {
  if (on) {
    const name = pluginName(plugin);
    const answer = await confirm({
      title: t("appBrowserScriptsAsk", { name }),
      message: t("appBrowserScriptsConsent", { sites: sitesOf(plugin) }),
      actions: [{ id: "enable", label: t("appBrowserScriptsEnable") }],
    });
    if (answer === null) return;
    await approve(plugin.identity, name);
  } else {
    await revoke(plugin.identity);
  }
  void syncExtensions();
}

/** 停用或待授权的插件只能关，不能开。 */
function ScriptRow(props: { plugin: PluginDto; title: string; description?: string; testID: string }): JSX.Element {
  void loadConsents();
  const failure = signal<string | null>(null);
  const on = () => hasConsent(props.plugin.identity);
  const runnable = () => pluginState(props.plugin) === "running";
  const toggle = async (checked: boolean) => {
    const plugin = untracked(() => props.plugin);
    failure.set(null);
    try {
      await change(plugin, checked);
    } catch (error) {
      failure.set(reasonOf(error));
    }
  };
  return (
    <Row
      title={props.title}
      description={runnable() ? props.description : t("appBrowserScriptsPluginOff")}
      toggle={{ checked: on(), onChange: (checked) => void toggle(checked) }}
      readOnly={!on() && !runnable()}
      error={failure()}
      testID={props.testID}
    />
  );
}

/** 系统 WebView 做不到按插件隔离地注入脚本时，只说明原因，不给开关。 */
function Unsupported(): JSX.Element {
  return (
    <Row
      title={t("appBrowserScriptsUnsupported")}
      description={t("appBrowserScriptsUnsupportedDetail", { version: browserFeatures()?.webViewVersion ?? "" })}
      icon="triangle-alert"
      testID="browser-scripts-unsupported"
    />
  );
}

const supported = (): boolean => browserFeatures()?.pageScripts !== false;

/** 插件页「页面脚本」一节里的开关；只用于本机上的插件。 */
export function ScriptsControl(props: { plugin: PluginDto }): JSX.Element {
  refreshFeatures();
  return (
    <If when={supported()} else={<Unsupported />}>
      <ScriptRow plugin={props.plugin} title={t("appBrowserScriptsRun")} testID="plugin-phone-scripts" />
    </If>
  );
}

/** 浏览器设置里本机带页面脚本的插件。 */
export function ScriptsSection(): JSX.Element {
  /** 当前主机不是本机时另取的本机插件列表。 */
  const fetched = signal<readonly PluginDto[] | null>(null);
  const failure = signal<string | null>(null);
  const active = usePageActive();
  const load = async () => {
    failure.set(null);
    try {
      fetched.set(await onLocal((rpc) => rpc.daemon.plugin.list()));
    } catch (error) {
      failure.set(reasonOf(error));
    }
  };
  effect(() => {
    if (!active() || !appVisible()) return;
    untracked(() => {
      refreshFeatures();
      if (session.hostId() !== LOCAL_HOST_ID) void load();
    });
  });
  const plugins = () => {
    const all = session.hostId() === LOCAL_HOST_ID ? session.current().data.daemonField("plugins") : fetched();
    return all?.filter((plugin) => plugin.contributions.pageScripts.length > 0) ?? null;
  };
  return (
    <SettingItem id={PAGE_SCRIPTS}>
      <Section title={t("appBrowserScripts")} footer={t("appBrowserScriptsFooter")} testID="browser-page-scripts">
        <If when={supported()} else={<Unsupported />}>
          <If when={plugins()?.length === 0}>
            <Row title={t("appBrowserScriptsEmpty")} />
          </If>
          <Each of={plugins() ?? []} key={(plugin) => plugin.identity}>
            {(plugin) => (
              <ScriptRow
                plugin={plugin()}
                title={pluginName(plugin())}
                description={sitesOf(plugin())}
                testID={`browser-script-${plugin().identity}`}
              />
            )}
          </Each>
        </If>
      </Section>
      <Problem text={failure()} />
    </SettingItem>
  );
}
