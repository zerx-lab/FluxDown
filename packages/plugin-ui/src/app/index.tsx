/**
 * What a plugin's own NSH interface (`contributes.views[].nsh`) uses to talk to FluxDown.
 * Published as `fluxdown-plugin-sdk/nsh`. The same bundle runs on every client.
 */
import { host, type JSX, mount, signal, View } from "nsh";
import type { PluginParams, ThemeSnapshot, ToastLevel } from "../protocol";
import { applyTheme } from "../ui/theme";

export type { ThemeSnapshot, ToastLevel };

const params = host.params as unknown as PluginParams;

const currentLocale = signal(params.locale);
const currentTheme = signal<ThemeSnapshot>(params.theme);
applyTheme(params.theme);
host.on("fluxdown.locale", (next: unknown) => currentLocale.set(String(next)));
host.on("fluxdown.theme", (next: unknown) => {
  currentTheme.set(next as ThemeSnapshot);
  applyTheme(next as ThemeSnapshot);
});

/** The plugin's identity, `author@name`. */
export const identity = (): string => params.identity;

/** The id of this view in the manifest. */
export const view = (): string => params.view;

/** The task a `taskDetail` view belongs to, else `null`. */
export const taskId = (): string | null => params.taskId;

/** The interface language (`en`, `zh`, …). Reactive: a binding that reads it follows changes. */
export const locale = (): string => currentLocale();

/** FluxDown's raw theme tokens. Reactive. For ready-to-use colors and sizes see `theme` in `fluxdown-plugin-sdk/nsh/ui`. */
export const themeTokens = (): ThemeSnapshot => currentTheme();

/**
 * Calls a handler the plugin's `main` script registered with `flux.rpc.handle(name, fn)`.
 * When the handler throws, rejects with an `Error` that has the same message.
 */
export async function invoke<T = unknown>(name: string, args: unknown = null): Promise<T> {
  try {
    return (await host.call("fluxdown.invoke", { name, args: args as never })) as T;
  } catch (error) {
    throw scriptError(error) ?? error;
  }
}

/**
 * The host rejects with the error details as JSON; `null` when the handler did not throw. A handler that was stopped
 * (time or memory limit) has code `internal`: its error stays as it is, so the interface can tell the two apart.
 */
function scriptError(error: unknown): Error | null {
  try {
    const { code, pluginDetail } = JSON.parse((error as Error).message) as {
      code?: string;
      pluginDetail?: { kind: string; message: string };
    };
    return code === "invalidArgument" && pluginDetail?.kind === "scriptError" ? new Error(pluginDetail.message, { cause: error }) : null;
  } catch {
    return null;
  }
}

/** Calls a FluxDown method (`daemon.*` or `agent.*`). Needs the `desktop` permission. */
export const call = <T = unknown>(method: string, args: unknown = null): Promise<T> =>
  host.call("fluxdown.call", { method, params: args as never }) as Promise<T>;

/** Shows a notification in the FluxDown window. */
export const toast = (level: ToastLevel, text: string): void => host.post("fluxdown.toast", { level, text });

/** Closes the window or dialog this view is in; `false` when it is an embedded page, which stays open. */
export function close(): boolean {
  if (params.closable) host.post("fluxdown.close", null);
  return params.closable;
}

/** Opens a FluxDown page, or one of this plugin's `activity` views. Throws for a page that does not exist. */
export function navigate(target: "downloads" | "rss" | "webhooks" | { view: string }): void {
  const route = typeof target === "string" ? target : `view:${target.view}`;
  if (!params.routes.includes(route)) throw new Error(`fluxdown.navigate: unknown target ${JSON.stringify(target)}`);
  host.post("fluxdown.navigate", { target: route });
}

/** Copies text to the clipboard. */
export const copy = (text: string): void => host.post("fluxdown.copy", { text });

/** Opens an `http`, `https` or `mailto` link outside FluxDown. */
export const openUrl = (url: string): void => host.post("fluxdown.openUrl", { url });

/** Mounts the view, filling the space it is given. It has no background of its own, so the page or dialog around it shows through. */
export function mountView(content: () => JSX.Element): void {
  mount(() => <View style={{ flexGrow: 1, alignSelf: "stretch" }}>{content()}</View>);
}
