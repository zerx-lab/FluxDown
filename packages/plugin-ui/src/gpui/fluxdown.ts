// `fluxdown` 模块，语义对应 `crates/plugin_ui/src/desktop.rs` 的 `FLUXDOWN_DECLARATIONS`。
import { host, signal } from "nsh";
import type { ToastLevel } from "../protocol";
import { hostTheme, params } from "./theme";

const locale = signal(params.locale ?? "en");
host.on("fluxdown.locale", (next: unknown) => locale.set(String(next)));

const LEVELS: readonly ToastLevel[] = ["info", "success", "warning", "error"];

export const fluxdown = {
  identity: (): string => params.identity ?? "",
  taskId: (): string | null => params.taskId ?? null,
  locale: (): string => locale(),
  theme: () => {
    const { revision, tokens } = hostTheme();
    return { revision, tokens };
  },
  call(method: string, args?: unknown): Promise<unknown> {
    if (!/^(daemon|agent)\./.test(method))
      throw new Error(`fluxdown.call: \`${method}\` is not allowed; only daemon.* and agent.* methods`);
    return host.call("fluxdown.call", { method, params: (args ?? null) as never });
  },
  invoke: (name: string, args?: unknown): Promise<unknown> => host.call("fluxdown.invoke", { name: String(name), args: (args ?? null) as never }),
  toast(level: ToastLevel, text: string): void {
    if (!LEVELS.includes(level)) throw new Error(`fluxdown.toast: unknown level \`${String(level)}\`; expected info, success, warning or error`);
    host.post("fluxdown.toast", { level, text: String(text) });
  },
  close(): boolean {
    if (!params.closable) return false;
    host.post("fluxdown.close", null);
    return true;
  },
  navigate(target: string | { view: string }): void {
    const route =
      typeof target === "string" ? target : typeof target?.view === "string" && target.view ? `view:${target.view}` : null;
    if (route === null || !params.routes?.includes(route))
      throw new Error(`fluxdown.navigate: unknown target ${JSON.stringify(target ?? null)}`);
    host.post("fluxdown.navigate", { target: route });
  },
};
