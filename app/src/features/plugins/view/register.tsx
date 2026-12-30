// 插件界面与贡献点（完整版）：插件页面与全局搜索、任务详情分段、任务菜单命令、插件提示。
// 贡献点跟当前主机走，都在绑定里读取。
import type { JSX } from "nsh";
import { cleanup, effect, untracked, View } from "nsh";
import { t } from "../../../i18n";
import {
  type CommandEntry,
  registerCommandSource,
  registerRoute,
  registerTaskActionSource,
  registerTaskSectionSource,
  router,
  type TaskActionEntry,
  type TaskSectionEntry,
} from "../../../shell";
import { activityViews, deriveDetailTabs, deriveTaskCommands, type PluginViewRef } from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { daemonField, hosts, session } from "../../../store";
import { showPluginToast } from "./navigate";
import { PluginSurface } from "./PluginSurface";
import { runPluginCommand } from "./commands";
import { PluginViewPage } from "./PluginViewPage";
import { oneLine } from "./text";

declare module "../../../shell/routes" {
  interface Routes {
    /** 插件声明的页面（`activity`、`window`）。 */
    pluginView: { identity: string; view: string };
  }
}

/** 插件分段排在自带分段之后；插件命令排在「传输」段末尾。 */
const AFTER_BUILTIN = 100;
/** 任务详情里内嵌界面的高度，插件没写时用它。 */
const EMBEDDED_HEIGHT = 480;

const plugins = (): readonly PluginDto[] => daemonField("plugins") ?? [];

const viewTitle = ({ view, pluginName }: PluginViewRef): string => oneLine(view.title || pluginName);

function pageCommands(): CommandEntry[] {
  return activityViews(plugins()).map((ref) => ({
    id: `plugin-view:${ref.identity}:${ref.view.id}`,
    title: () => viewTitle(ref),
    icon: "app-window",
    keywords: () => [oneLine(ref.pluginName)],
    run: () => router.push({ name: "pluginView", identity: ref.identity, view: ref.view.id }),
  }));
}

function detailSections(): TaskSectionEntry[] {
  return deriveDetailTabs(plugins()).map((tab, index) => {
    const height = (tab.view.nsh ?? tab.view.desktop)?.height ?? EMBEDDED_HEIGHT;
    return {
      id: tab.value,
      order: AFTER_BUILTIN + index,
      title: () => viewTitle(tab),
      visible: () => true,
      component: (props: { taskId: string }): JSX.Element => (
        <View class="self-stretch" style={{ height }}>
          <PluginSurface identity={tab.identity} view={tab.view.id} taskId={props.taskId} />
        </View>
      ),
    };
  });
}

function taskCommands(): TaskActionEntry[] {
  const host = session.current();
  return deriveTaskCommands(plugins()).map(({ identity, pluginName, command }, index) => ({
    id: `plugin:${identity}:${command.id}`,
    section: "transfer",
    order: AFTER_BUILTIN + index,
    places: { list: "menu", detail: "menu", selection: "menu" },
    icon: () => "app-window",
    label: () => `${oneLine(pluginName)}: ${oneLine(command.title)}`,
    state: () => (session.readonly() ? { reason: t("appActionOffline") } : "ready"),
    run: (tasks) => {
      const name = untracked(() => hosts.name(host.hostId));
      return runPluginCommand(
        { rpc: host.rpc, name },
        identity,
        { id: command.id, label: oneLine(command.title) || command.id },
        tasks.map((task) => task.taskId),
      );
    },
  }));
}

export function register(): void {
  registerRoute("pluginView", PluginViewPage);
  registerCommandSource(pageCommands);
  registerTaskSectionSource(detailSections);
  registerTaskActionSource(taskCommands);
  // 插件自己发的提示（`ctx.toast`）；只显示当前主机的。
  effect(() => {
    const { data } = session.current();
    cleanup(
      data.onPluginEvent((event) => {
        if (event.type === "pluginToast") showPluginToast(event.data.level, event.data.text);
      }),
    );
  });
}
