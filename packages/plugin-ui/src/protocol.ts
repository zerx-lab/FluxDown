// 插件界面运行时与宿主之间的契约（PC = `crates/plugin_ui/src/nsh/`，Web = `web/src/pages/plugins/nsh/`）。
// 三种界面都是一个 NSH 应用，只经 NSH 的 host 通道与宿主通信：
//   app      插件自带的 NSH bundle（manifest `contributes.views[].nsh`），经 SDK 的 `fluxdown` 模块使用本契约
//   portable 旧的可移植视图：daemon 会话产出数据树，由 `src/portable` 渲染
//   gpui     旧的 GPUI Shell 脚本：由 `src/gpui` 兼容层运行（PC 仍由 gpui-shell 原生运行，不走这里）

/** 与 `native/protocol/src/plugin_view/` 的 `ViewNode` 相同。 */
export interface ViewNode {
  id: string;
  k: string;
  p?: Record<string, unknown>;
  c?: ViewNode[];
}

/** 与 `ViewEventDto` 相同。 */
export interface ViewEvent {
  type: string;
  value?: unknown;
  key?: string;
  action?: string;
}

/**
 * 主题快照。`tokens` 与旧接口 `fluxdown.theme().tokens` 相同（`fluxdown_ui_theme::resolved_token_map`）：
 * 键同 `website-v2/src/lib/gpui-theme/registry.json`，值为已解析的颜色 `#rrggbbaa`、数值（长度为 px）、
 * 字符串或阴影数组。
 */
export interface ThemeSnapshot {
  revision: number;
  dark: boolean;
  tokens: Record<string, string | number | unknown[]>;
}

/** 应用启动时即可同步读取的参数（`host.params`）。 */
export interface PluginParams {
  mode: "app" | "portable" | "gpui";
  identity: string;
  view: string;
  taskId: string | null;
  locale: string;
  theme: ThemeSnapshot;
  /** 承载容器能否被 `close()` 关闭（独立窗口、弹窗为 true，内嵌页为 false）。 */
  closable: boolean;
  /** `navigate()` 可接受的目标：内置页名，以及本插件的 `view:<id>`。 */
  routes: string[];
  /** 有 `desktop` 权限：`call`、文件与进程接口可用。 */
  privileged: boolean;
  /** 仅 `mode: "portable"`：首帧。 */
  portable?: PortableFrame;
}

/** 可移植视图的当前画面。宿主负责会话、增量合并与重同步，这里只收整棵树。 */
export interface PortableFrame {
  /** 只在树变化时加一；旧于已显示的帧应忽略。横幅、单位变化沿用同一版本号重发。 */
  revision: number;
  tree: ViewNode;
  /** 会话或插件报错时显示在内容上方的横幅，已本地化。 */
  banner: string | null;
  /** 「文件大小单位」设置：`legacy` = KB / MB，`iec` = KiB / MiB，均按 1024 进制。 */
  fileSizeUnits: "legacy" | "iec";
}

/** 宿主 → 应用（`host.on`）。 */
export interface HostEvents {
  "fluxdown.theme": ThemeSnapshot;
  "fluxdown.locale": string;
  "portable.frame": PortableFrame;
}

/** 应用 → 宿主，有返回值（`host.call`）。 */
export interface HostCalls {
  /** 仅 `daemon.*` / `agent.*`，且需要 `desktop` 权限。 */
  "fluxdown.call": { args: { method: string; params: unknown }; result: unknown };
  /** 调用插件 `main` 里 `flux.ui.handle` 注册的处理函数。 */
  "fluxdown.invoke": { args: { name: string; args: unknown }; result: unknown };
  "portable.event": { args: { node: string; event: ViewEvent }; result: null };
  /** `flux-image:<uuid>` 对应的图片，返回 data URL。 */
  "portable.image": { args: { id: string }; result: string };
}

export type ToastLevel = "info" | "success" | "warning" | "error";

/** 应用 → 宿主，无返回值（`host.post`）。 */
export interface HostPosts {
  "fluxdown.toast": { level: ToastLevel; text: string };
  "fluxdown.close": null;
  /** `target` 必须在 `params.routes` 内，由应用侧先行校验并同步抛错。 */
  "fluxdown.navigate": { target: string };
  /** 写剪贴板。NSH 的 `clipboard` 能力会同时放开读取，只给有 `desktop` 权限的插件，其余经宿主写。 */
  "fluxdown.copy": { text: string };
  /** 打开外部链接（只允许 http / https / mailto）。 */
  "fluxdown.openUrl": { url: string };
  /** 旧桌面脚本压缩到最小仍需要的宽度。只由手机上的兼容层发出，宿主据此加宽画面。 */
  "fluxdown.contentWidth": { width: number };
}
