// 插件命令。`palette` 命令在插件页面上收在「更多」，没有可打开的界面时列在插件详情页；任务菜单里的见 `register.tsx`。
import { signal, untracked } from "nsh";
import { t } from "../../../i18n";
import { derivePaletteCommands } from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { type PageHost, toast } from "../../../shell";
import { pluginFailureText } from "../manage/errors";
import { pluginToasts } from "./navigate";
import { oneLine } from "./text";

/** 正在执行的命令；同一个没回来之前不再发。 */
const running = signal<ReadonlySet<string>>(new Set());

/** 返回是否成功；结果都有提示。 */
export async function runPluginCommand(
  host: { rpc: PageHost["rpc"]; name: string },
  identity: string,
  command: { id: string; label: string },
  taskIds: string[] = [],
): Promise<boolean> {
  const key = JSON.stringify([host.name, identity, command.id, taskIds]);
  if (untracked(running).has(key)) return false;
  running.set(new Set(untracked(running)).add(key));
  const said = pluginToasts;
  try {
    await host.rpc.daemon.plugin.command({ identity, command: command.id, taskIds });
    if (said === pluginToasts) toast.show({ tone: "success", text: t("appPluginCommandDone", { name: command.label }) });
    return true;
  } catch (error) {
    toast.show({ tone: "error", text: t("pluginCommandFailed", { message: pluginFailureText(error, host.name) }) });
    return false;
  } finally {
    const rest = new Set(untracked(running));
    rest.delete(key);
    running.set(rest);
  }
}

export interface PaletteCommand {
  id: string;
  label: string;
  busy: () => boolean;
  run: () => void;
}

export const paletteCommands = (host: PageHost, plugin: PluginDto): PaletteCommand[] =>
  derivePaletteCommands(plugin).map((command) => {
    const label = oneLine(command.title) || command.id;
    return {
      id: command.id,
      label,
      busy: () => running().has(JSON.stringify([host.name(), plugin.identity, command.id, []])),
      run: () => void runPluginCommand({ rpc: host.rpc, name: host.name() }, plugin.identity, { id: command.id, label }),
    };
  });
