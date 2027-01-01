// 外壳注册的网页组件（CONTRACT §3.11）：一个组件显示一个标签页。
import { type NativeComponentRef, nativeComponent } from "nsh";
import type { CaptureRequest } from "../../bridge";

export interface PageProps {
  tabId: string;
  resourceVersion: string | null;
  /** 首次打开的地址；之后换地址用 `load` 命令。 */
  url: string | null;
  /** 正在显示；为 false 时网页暂停。 */
  active: boolean;
  incognito: boolean;
  desktopSite: boolean;
  /** 上面浮着玻璃，它要取网页的画面来模糊。 */
  underGlass: boolean;
}

export interface PageNavigation {
  url: string;
  title: string;
  loading: boolean;
  /** 0–100。 */
  progress: number;
  canGoBack: boolean;
  canGoForward: boolean;
  /** `invalid`：用户选了「仅本次继续」的证书错误。 */
  security: "secure" | "insecure" | "invalid";
}

export interface PageResource {
  id: string;
  url: string;
  kind: "video" | "audio" | "hls" | "dash" | "file";
  name: string | null;
  mime: string | null;
  size: number | null;
  width: number | null;
  height: number | null;
  durationMs: number | null;
  /** 受 DRM 保护。 */
  protected: boolean;
  /** 声音在另一个文件里；下载时外壳一起交给引擎，合成一个。 */
  audioUrl: string | null;
  /** 相同的是同一个视频的几种画质；null 时按地址归类。 */
  group: string | null;
  /** 主框架自己见过这一项，且没有把它当成别的条目的音轨：别的条目把它报成音轨不算数。 */
  standalone: boolean;
}

export interface PageProblem {
  code: "dns" | "connect" | "timeout" | "certificate" | "http" | "crashed" | "other";
  /** `http` 是状态码，`certificate` 是原因代号，其余是给开发者看的原文。 */
  message: string;
  /** 外壳写好的说明，可以直接显示，如系统 WebView 已停用时怎么办。 */
  text?: string;
  url: string;
}

/** 长按落在什么上面；取不到的为 null。 */
export interface PagePress {
  link: string | null;
  image: string | null;
  /** 图片是网页在内存里生成的：`image` 只是凭据，只能原样交给 `browser.download`。 */
  imageInMemory: boolean;
  media: string | null;
  text: string | null;
}

/** 网页要打开其他应用，等用户决定。 */
export interface ExternalRequest {
  id: string;
  url: string;
  appLabel: string | null;
  /** 为 false 时是网页里嵌入的内容（广告、播放器）要求的，不是这个网站自己。 */
  mainFrame: boolean;
  /** 由用户的点按引起，不是网页自己发起的。 */
  byUser: boolean;
}

/** 插件脚本调用 `fluxdown.*`；`message` 是脚本给出的 JSON，不可信，其余由外壳给出。 */
export interface ScriptCall {
  id: string;
  identity: string;
  url: string;
  message: string;
}

export interface PageEvents {
  navigation: PageNavigation;
  resources: { documentId: string; version: string; previousVersion: string | null; reset: boolean; added: PageResource[] };
  download: CaptureRequest;
  openTab: { url: string; foreground: boolean };
  /** 要关掉这个标签页。`blank`：从未显示过网页，只触发了下载；其余是网页或用户在弹窗里要求的。 */
  close: { blank: boolean };
  longPress: PagePress;
  /** 点了视频上的下载按钮；这个视频正在用的地址，认不出时为空。 */
  mediaTap: { urls: string[] };
  scriptCall: ScriptCall;
  external: ExternalRequest;
  scroll: { direction: "up" | "down" | "end" };
  fullscreen: { on: boolean };
  /** `index` 从 0 起。 */
  findResult: { index: number; count: number };
  error: PageProblem;
}

export const WebPage = nativeComponent<PageProps, PageEvents>("fluxdown.browser", {
  props: ["tabId", "resourceVersion", "url", "active", "incognito", "desktopSite", "underGlass"],
  events: [
    "navigation",
    "resources",
    "download",
    "openTab",
    "close",
    "longPress",
    "mediaTap",
    "scriptCall",
    "external",
    "scroll",
    "fullscreen",
    "findResult",
    "error",
  ],
});

/** 组件命令与参数。 */
export interface PageCommands {
  load: { url: string };
  reload: undefined;
  stop: undefined;
  back: undefined;
  forward: undefined;
  find: { text: string };
  findNext: { forward: boolean };
  clearFind: undefined;
  syncResources: undefined;
  proceedCertificate: undefined;
  openExternal: { id: string; allow: boolean };
  exitFullscreen: undefined;
  /** 答复 `scriptCall`；`reply` 是 JSON，每个 `id` 只答一次。 */
  scriptReply: { id: string; reply: string };
  /** 把插件脚本找到的音视频加进本页的资源。 */
  addMedia: { items: { url: string; title: string | null; mime: string | null }[] };
}

export function command<K extends keyof PageCommands>(
  page: NativeComponentRef | undefined,
  name: K,
  ...[args]: PageCommands[K] extends undefined ? [] : [PageCommands[K]]
): void {
  page?.command(name, args);
}
