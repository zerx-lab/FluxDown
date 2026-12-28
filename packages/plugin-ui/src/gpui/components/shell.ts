// `gpui-kit` 的 `View`、`gpui-base` 的 `set_theme`、`gpui-fps` 与 `fluxdown`。
import { cleanup, type JSX, setFpsMode } from "nsh";
import type { Element } from "../element";
import { fluxdown } from "../fluxdown";
import { setTheme } from "../theme";
import { invalidateAll, View } from "../view";
import { component, type DrawProps, provide } from "./registry";

let fpsVisible = false;

const fps = {
  show_fps_monitor(): void {
    fpsVisible = true;
    setFpsMode("expanded");
  },
  hide_fps_monitor(): boolean {
    const was = fpsVisible;
    fpsVisible = false;
    setFpsMode("hidden");
    return was;
  },
  fps_monitor_visible: () => fpsVisible,
  fps_monitor: () => monitor(),
};

/** `fps_monitor()` 元素：挂载期间打开 NSH 自带的帧率浮层。 */
function Monitor(_props: DrawProps): JSX.Element {
  setFpsMode("expanded");
  cleanup(() => {
    if (!fpsVisible) setFpsMode("hidden");
  });
  return undefined;
}
const monitor = component("kit.fps_monitor", { draw: Monitor }) as () => Element;

provide("gpui-kit", { View });
provide("gpui-base", {
  set_theme(next: Parameters<typeof setTheme>[0]) {
    setTheme(next);
    invalidateAll();
  },
});
provide("gpui-fps", fps);
provide("fluxdown", fluxdown);
