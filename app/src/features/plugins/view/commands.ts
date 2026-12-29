// 插件命令。`palette` 命令在插件页面上收在「更多」，没有可打开的界面时列在插件详情页；任务菜单里的见 `register.tsx`。
import { t } from "../../../i18n";
import { derivePaletteCommands } from "../../../shared/pluginView";
import type { PluginDto } from "../../../shared/protocol";
import { type PageHost, toast } from "../../../shell";
import { pluginFailureText } from "../manage/errors";
import { oneLine } from "./text";

/** 返回是否成功；失败时提示原因。 */
export async function runPluginCommand(
  host: { rpc: PageHost["rpc"]; name: string },
  identity: string,
  command: string,
  taskIds: string[] = [],
): Promise<boolean> {
  try {
    await host.rpc.daemon.plugin.command({ identity, command, taskIds });
    return true;
  } catch (error) {
    toast.show({ tone: "error", text: t("pluginCommandFailed", { message: pluginFailureText(error, host.name) }) });
    return false;
  }
}

export interface PaletteCommand {
  id: string;
  label: string;
  run: () => void;
}

export const paletteCommands = (host: PageHost, plugin: PluginDto): PaletteCommand[] =>
  derivePaletteCommands(plugin).map((command) => ({
    id: command.id,
    label: oneLine(command.title) || command.id,
    run: () => void runPluginCommand({ rpc: host.rpc, name: host.name() }, plugin.identity, command.id),
  }));
