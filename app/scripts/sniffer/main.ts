// 内置浏览器的网页脚本：在每个文档开始时注入，把扩展的嗅探钩子接到外壳。
//
// 与网页在同一个环境里运行，外壳把这里发出的内容一律当作不可信的候选。
// 上报的形状见 `app/android/core` 的 `PageReport`。

import { compileBundled } from "@/rules/engine";
import { EV_CONFIG, EV_REPORT, decodeDetail, type ReportDetail } from "@/page/bridge";
import { start } from "@/page/hooks";
import type { DashManifest } from "@/utils/dash-manifest";
import { isPageChange } from "@/utils/page-nav";
import { connectFiles, type Shell } from "./files";

declare global {
  /** 外壳注册的消息对象；系统 WebView 不支持时没有。 */
  var fluxdownPage: Shell | undefined;
}

const MAX_LINKS = 128;
const MAX_MESSAGE = 64 * 1024;

const isWeb = (url: unknown): url is string => typeof url === "string" && /^https?:\/\//i.test(url);
const absolute = (url: string): string => new URL(url, location.href).href;
const positive = (value: number | undefined): number | undefined =>
  value !== undefined && Number.isFinite(value) && value > 0 ? Math.round(value) : undefined;

function connect(shell: Shell): void {
  // 先取下原方法：网页之后改写 JSON 或消息对象不影响上报。
  const post = shell.postMessage.bind(shell);
  const encode = JSON.stringify;
  const rules = compileBundled();
  let navigation = 0;

  const send = (message: Record<string, unknown>): void => {
    const text = encode(message);
    if (text.length <= MAX_MESSAGE) post(text);
  };

  /** 告诉钩子换了页面：它按页面去重，不换代就不会再报同一个地址。 */
  const configure = (): void => {
    const detail = encode({ sniff: true, floatButton: false, bodyWatch: [], sid: "app", nav: navigation });
    document.dispatchEvent(new CustomEvent(EV_CONFIG, { detail }));
  };

  const report = (detail: ReportDetail): void => {
    switch (detail.t) {
      case "resource":
        // 只在接口返回里出现、页面没有请求过的地址多半是推荐列表。
        if (detail.via === "json") return;
        {
          const url = absolute(detail.url);
          if (rules.isIgnored(url, location.href, false, detail.mime)) return;
          send({ t: "resource", url, mime: detail.mime, size: positive(detail.size) });
        }
        return;
      case "hls": {
        const { children, segmentDirs, variants = [], protected: drm } = detail.playlist;
        const best = variants.reduce<(typeof variants)[number] | undefined>(
          (top, item) => ((item.height ?? 0) > (top?.height ?? 0) ? item : top),
          undefined,
        );
        send({
          t: "hls",
          url: absolute(detail.url),
          children: children.slice(0, MAX_LINKS),
          segmentDirs: segmentDirs.slice(0, MAX_LINKS),
          width: best?.width,
          height: best?.height,
          protected: drm === true,
        });
        return;
      }
      case "manifest": {
        const { video, audio } = detail.manifest as DashManifest;
        const tracks = [...video, ...audio];
        if (tracks.length === 0) return;
        const url = absolute(detail.manifestUrl);
        // 从接口 JSON 里认出的轨道没有可以交给引擎的清单地址。
        if (rules.classify(url) !== "stream" && !/\.mpd(?:[?#]|$)/i.test(url)) return;
        send({
          t: "dash",
          url,
          segmentDirs: [...new Set(tracks.map((track) => track.url.replace(/[?#].*$/, "").replace(/[^/]*$/, "")))].slice(0, MAX_LINKS),
          width: video[0]?.width,
          height: video[0]?.height,
          protected: tracks.every((track) => track.protected === true),
        });
        return;
      }
      case "pageUrl":
        if (!isPageChange(detail.kind, detail.from, location.href)) return;
        navigation++;
        configure();
        if (window === window.top) send({ t: "page" });
        return;
    }
  };

  document.addEventListener(EV_REPORT, (event) => {
    try {
      const detail = decodeDetail((event as CustomEvent).detail) as ReportDetail | null;
      if (detail) report(detail);
    } catch {
      // 识别失败不影响网页。
    }
  });

  const describe = (media: HTMLMediaElement, drm: boolean): void => {
    if (!isWeb(media.currentSrc)) return;
    const video = media instanceof HTMLVideoElement ? media : null;
    send({
      t: "media",
      url: media.currentSrc,
      // 只有声音的 <video> 没有画面尺寸。
      kind: video && video.videoWidth > 0 ? "video" : "audio",
      width: positive(video?.videoWidth),
      height: positive(video?.videoHeight),
      durationMs: positive(media.duration * 1000),
      protected: drm,
    });
  };
  // 媒体事件不冒泡，在捕获阶段收。
  document.addEventListener("loadedmetadata", (event) => {
    if (event.target instanceof HTMLMediaElement) describe(event.target, false);
  }, true);
  document.addEventListener("encrypted", (event) => {
    if (event.target instanceof HTMLMediaElement) describe(event.target, true);
  }, true);

  document.addEventListener("contextmenu", (event) => {
    const media = event.composedPath().find((node) => node instanceof HTMLMediaElement);
    if (media instanceof HTMLMediaElement && isWeb(media.currentSrc)) send({ t: "press", url: media.currentSrc });
  }, true);

  start();
  configure();
  connectFiles(shell, send);
}

try {
  if (globalThis.fluxdownPage) connect(globalThis.fluxdownPage);
} catch {
  // 网页必须照常打开。
}
