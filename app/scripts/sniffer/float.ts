// 视频上的下载按钮。手机没有悬停：正在播放或刚播放过的视频在一角显示，几秒没人碰就淡出，
// 再碰视频时出现。按钮放在 closed shadow root 里，网页收不到它上面的事件。

import { MIN_TARGET_H, MIN_TARGET_W } from "../../../fluxDown/page/media-tracker";

export const SIZE = 40;
const MARGIN = 8;
export const FADE_MS = 4000;
/** 暂停超过这么久就不算「刚播放过」。 */
const RECENT_MS = 5 * 60_000;
const BLOCKED = ["pointerdown", "pointerup", "pointercancel", "touchstart", "touchend", "mousedown", "mouseup", "click", "dblclick", "contextmenu"];
const SVG = "http://www.w3.org/2000/svg";

export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

export interface Viewport {
  width: number;
  height: number;
}

export interface Video {
  readonly el: HTMLMediaElement;
  readonly tag: "video" | "audio";
  playing: boolean;
  lastPlayedAt: number;
}

/** 够大、看得见一半以上、没被 page 规则排除、正在或刚刚播放的视频里挑一个。 */
export function pickVideo<T extends Video>(
  videos: readonly T[],
  viewport: Viewport,
  now: number,
  excluded: (el: HTMLMediaElement) => boolean,
): T | null {
  let best: T | null = null;
  let bestScore = [0, 0, 0];
  for (const video of videos) {
    if (video.tag !== "video" || !video.el.isConnected) continue;
    if (!video.playing && !(video.lastPlayedAt > 0 && now - video.lastPlayedAt < RECENT_MS)) continue;
    const rect = video.el.getBoundingClientRect();
    if (rect.width < MIN_TARGET_W || rect.height < MIN_TARGET_H) continue;
    const width = Math.min(rect.right, viewport.width) - Math.max(rect.left, 0);
    const height = Math.min(rect.bottom, viewport.height) - Math.max(rect.top, 0);
    if (width <= 0 || height <= 0 || width * height < (rect.width * rect.height) / 2) continue;
    if (excluded(video.el)) continue;
    const score = [video.playing ? 1 : 0, video.lastPlayedAt, rect.width * rect.height];
    const better = score.findIndex((value, index) => value !== bestScore[index]);
    if (!best || (better >= 0 && score[better] > bestScore[better])) {
      best = video;
      bestScore = score;
    }
  }
  return best;
}

/** 右上角：播放器的控件多在底部与中间。`inset` 是离视频顶部至少留出的距离；放不下时为 null。 */
export function placeButton(rect: Box, viewport: Viewport, inset: number): { x: number; y: number } | null {
  const x = Math.min(rect.right, viewport.width) - MARGIN - SIZE;
  const y = Math.max(rect.top + Math.max(inset, MARGIN), MARGIN);
  const fits = x >= Math.max(rect.left, 0) && y + SIZE <= Math.min(rect.bottom, viewport.height);
  return fits ? { x, y } : null;
}

export interface FloatOptions {
  videos(): readonly Video[];
  excluded(el: HTMLMediaElement): boolean;
  insets(): readonly { selector: string; top: number }[];
  tap(el: HTMLMediaElement): void;
}

export class FloatButton {
  private host: HTMLElement | null = null;
  private target: Video | null = null;
  private visible = false;
  private fadeTimer: number | undefined;
  private frame = false;
  private resize: ResizeObserver | null = null;

  /** 在网页脚本运行前构造，事件监听才能排在网页前面。 */
  constructor(private readonly options: FloatOptions) {
    for (const type of BLOCKED) {
      window.addEventListener(type, this.onEvent, { capture: true, passive: type.startsWith("touch") });
    }
    document.addEventListener("visibilitychange", this.onPageState);
    document.addEventListener("fullscreenchange", this.onPageState);
    document.addEventListener("webkitfullscreenchange", this.onPageState);
  }

  /** 视频状态变了；合并到下一帧处理。 */
  update = (): void => {
    if (this.frame) return;
    this.frame = true;
    requestAnimationFrame(() => {
      this.frame = false;
      this.refresh(false);
    });
  };

  private onPageState = (): void => {
    if (document.visibilityState === "hidden") this.hide();
    else this.update();
  };

  private onEvent = (event: Event): void => {
    if (this.host !== null && event.target === this.host) {
      // 不让网页看到按钮上的操作（不对触摸调用 preventDefault，否则没有 click）。
      event.stopImmediatePropagation();
      if (event.type === "contextmenu") event.preventDefault();
      if (event.type === "click" && this.target) {
        event.preventDefault();
        this.options.tap(this.target.el);
        this.show();
      }
      return;
    }
    if (event.type !== "pointerdown" || this.options.videos().length === 0) return;
    const { clientX, clientY } = event as PointerEvent;
    const touched = this.options.videos().some((video) => {
      const rect = video.el.getBoundingClientRect();
      return clientX >= rect.left && clientX <= rect.right && clientY >= rect.top && clientY <= rect.bottom;
    });
    if (touched) this.refresh(true);
  };

  /** `touched`：用户刚碰了视频，淡出的按钮重新出现。 */
  private refresh(touched: boolean): void {
    if (document.visibilityState === "hidden" || document.fullscreenElement) {
      this.hide();
      return;
    }
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    const next = pickVideo(this.options.videos(), viewport, Date.now(), this.options.excluded);
    if (!next) {
      this.hide();
    } else if (next !== this.target || touched) {
      this.target = next;
      this.show();
    } else if (this.visible) {
      this.position();
    }
  }

  private show(): void {
    const host = (this.host ??= this.create());
    if (!host.isConnected) document.documentElement.append(host);
    if (!this.position()) return;
    if (!this.visible) {
      this.visible = true;
      window.addEventListener("scroll", this.update, { capture: true, passive: true });
      window.addEventListener("resize", this.update, { passive: true });
      if (typeof ResizeObserver !== "undefined" && this.target) {
        this.resize = new ResizeObserver(this.update);
        this.resize.observe(this.target.el);
      }
    }
    this.paint(true);
    window.clearTimeout(this.fadeTimer);
    this.fadeTimer = window.setTimeout(() => this.conceal(), FADE_MS);
  }

  /** 把按钮挪到目标视频的角上；放不下时收起。 */
  private position(): boolean {
    const el = this.target?.el;
    if (!el || !this.host) return false;
    const inset = this.options.insets().reduce((top, rule) => {
      try {
        return el.closest(rule.selector) ? Math.max(top, rule.top) : top;
      } catch {
        return top;
      }
    }, 0);
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    const place = placeButton(el.getBoundingClientRect(), viewport, inset);
    if (!place) {
      this.conceal();
      return false;
    }
    this.host.style.setProperty("left", `${place.x}px`, "important");
    this.host.style.setProperty("top", `${place.y}px`, "important");
    return true;
  }

  private paint(shown: boolean): void {
    this.host?.style.setProperty("opacity", shown ? "1" : "0", "important");
    this.host?.style.setProperty("visibility", shown ? "visible" : "hidden", "important");
  }

  /** 淡出：不再跟随，也不留定时器。 */
  private conceal(): void {
    window.clearTimeout(this.fadeTimer);
    this.fadeTimer = undefined;
    if (!this.visible) return;
    this.visible = false;
    window.removeEventListener("scroll", this.update, { capture: true });
    window.removeEventListener("resize", this.update);
    this.resize?.disconnect();
    this.resize = null;
    this.paint(false);
  }

  private hide(): void {
    this.conceal();
    this.target = null;
  }

  private create(): HTMLElement {
    const host = document.createElement("fluxdown-float");
    const still = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    host.style.cssText =
      `all:initial!important;position:fixed!important;display:block!important;width:${SIZE}px!important;` +
      `height:${SIZE}px!important;z-index:2147483647!important;opacity:0!important;visibility:hidden!important;` +
      (still ? "" : "transition:opacity .2s,visibility .2s!important;");
    const root = host.attachShadow({ mode: "closed" });
    const button = document.createElement("button");
    button.type = "button";
    button.setAttribute("aria-label", /^zh/i.test(navigator.language) ? "下载此视频" : "Download this video");
    button.style.cssText =
      `display:flex;align-items:center;justify-content:center;width:${SIZE}px;height:${SIZE}px;margin:0;padding:0;` +
      "border:0;border-radius:50%;background:rgba(0,0,0,.6);color:#fff;touch-action:manipulation;" +
      "-webkit-tap-highlight-color:transparent;";
    // 逐个创建节点：有的网页启用了 Trusted Types，不能写 innerHTML。
    const icon = document.createElementNS(SVG, "svg");
    for (const [name, value] of [["width", "20"], ["height", "20"], ["viewBox", "0 0 24 24"], ["fill", "none"], ["stroke", "currentColor"], ["stroke-width", "2.2"], ["stroke-linecap", "round"], ["stroke-linejoin", "round"], ["aria-hidden", "true"]]) {
      icon.setAttribute(name, value);
    }
    const path = document.createElementNS(SVG, "path");
    path.setAttribute("d", "M12 4v11m-5-5 5 5 5-5M5 20h14");
    icon.append(path);
    button.append(icon);
    root.append(button);
    return host;
  }
}
