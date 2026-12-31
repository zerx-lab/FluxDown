// 内置浏览器的网页脚本：在每个文档开始时注入，把扩展的嗅探钩子、DOM 扫描与嗅探规则接到外壳。
// 外壳拼成 `((fluxdownConfig)=>{…})(配置)`。
//
// 与网页在同一个环境里运行，外壳把这里发出的内容一律当作不可信的候选。
// 上报的形状见 `app/android/core` 的 `PageReport`。

import { EV_CONFIG, EV_MEDIA, EV_REPORT, EV_SHADOW, decodeDetail, type MediaDetail, type ReportDetail } from "../../../fluxDown/page/bridge";
import { runDomRule, type DomRuleHit } from "../../../fluxDown/page/dom-scan";
import { start } from "../../../fluxDown/page/hooks";
import { MediaTracker, type ElementPayload } from "../../../fluxDown/page/media-tracker";
import type { PageHints } from "../../../fluxDown/rules/engine";
import { parseDashJsonText } from "../../../fluxDown/utils/dash-manifest";
import { hlsSegmentDir } from "../../../fluxDown/utils/hls-playlist";
import { isPageChange } from "../../../fluxDown/utils/page-nav";
import { SNIFF_MAX_RESOURCES_DEFAULT } from "../../../fluxDown/utils/sniff-limit";
import { compileConfig, type SnifferConfig } from "./config";
import { DomScanner } from "./dom";
import { connectFiles, type Shell } from "./files";
import { FloatButton } from "./float";
import {
  MAX_DIRS,
  MAX_TITLE,
  bodyMessages,
  domMessages,
  manifestMessages,
  matchPageUrl,
  responseMessage,
  type MediaMessage,
  type ResourceMessage,
  type StageMessage,
} from "./stages";
import { TrackOwners, isWeb, manifestTracks, pairMessage, pairOf, positive, tapUrls, trackKey, type Seen } from "./tracks";

declare global {
  /** 外壳注册的消息对象；系统 WebView 不支持时没有。 */
  var fluxdownPage: Shell | undefined;
}
/** 外壳包在脚本外面的参数。 */
declare const fluxdownConfig: SnifferConfig | null;

const MAX_MESSAGE = 64 * 1024;
/** 各处记忆的条数上限，长时间开着的单页应用不无限增长。 */
const MAX_REMEMBERED = 1000;
const DOM_RULE_MS = 1000;

function remember<K, V>(known: Map<K, V>, key: K, value: V): void {
  known.set(key, value);
  if (known.size > MAX_REMEMBERED) known.delete(known.keys().next().value as K);
}

function connect(shell: Shell, config: SnifferConfig | null): void {
  // 先取下原方法：网页之后改写 JSON 或消息对象不影响上报。
  const post = shell.postMessage.bind(shell);
  const encode = JSON.stringify;
  const top = window === window.top;
  const pageUrl = (): string => matchPageUrl(top, location, document.referrer);
  const rules = compileConfig(config, [location.href, pageUrl()]);
  const absolute = (url: string): string => new URL(url, location.href).href;
  const key = (url: string): string => rules.dedupeKey(url, pageUrl());
  let navigation = 0;

  const send = (message: object): void => {
    let text = encode(message);
    // 画质太多、地址太长时丢掉排在后面的低画质。
    while (text.length > MAX_MESSAGE && "items" in message && Array.isArray(message.items) && message.items.length > 1) {
      message.items.pop();
      text = encode(message);
    }
    if (text.length <= MAX_MESSAGE) post(text);
  };

  // -- 本页见过的东西 --

  const sent = new Map<string, true>();
  const seen = new Map<string, Seen>();
  /** 清单与规则认出的整文件。 */
  const owned = new TrackOwners();
  /** MSE 配成对的整文件：按钮认得出它们；不算归属，配对消息之后还能补上画面尺寸。 */
  const paired = new Map<string, string>();
  /** 播放列表的子列表与分片目录 → 播放列表地址。 */
  const playlists = new Map<string, string>();
  const blobs = new Map<string, string>();
  const resolve = (url: string): string => (url.startsWith("blob:") ? (blobs.get(url) ?? url) : url);

  const ownerOf = (url: string): string | null => {
    const track = owned.of(url);
    if (track !== undefined) return track;
    const child = playlists.get(url);
    if (child !== undefined) return child;
    const dir = hlsSegmentDir(url);
    if (dir === null) return null;
    for (const [prefix, owner] of playlists) if (prefix.endsWith("/") && dir.startsWith(prefix)) return owner;
    return null;
  };

  /** 同样的内容只报一次。 */
  const once = (message: object): void => {
    const text = encode(message);
    if (sent.has(text)) return;
    remember(sent, text, true);
    send(message);
  };

  /** 归入某个视频的整文件不再单独上报。 */
  const offer = (message: ResourceMessage | MediaMessage): void => {
    if (owned.listed(message)) once(message);
  };

  const publish = (messages: StageMessage[]): void => {
    for (const message of messages) {
      if (message.t === "tracks" || message.t === "dash") {
        const { members = [], ...wire } = message;
        owned.add(members);
        once(wire);
      } else {
        offer(message);
      }
    }
  };

  // -- page 规则 --

  let hints: PageHints = { titles: [], players: [], insets: [] };
  const applyHints = (): void => {
    const found = [...new Set([location.href, pageUrl()])].map((url) => rules.pageHints(url));
    hints = {
      titles: found.flatMap((item) => item.titles),
      players: found.flatMap((item) => item.players),
      insets: found.flatMap((item) => item.insets),
    };
    tracker.setHints(hints.titles, hints.players.map((player) => player.selector));
  };

  // -- 播放元素 --

  const states = new WeakMap<Element, ElementPayload>();
  const describe = (state: ElementPayload): void => {
    const element = tracker.get(state.key)?.el;
    if (!element) return;
    states.set(element, state);
    const durationMs = positive(element.duration * 1000);
    const url = state.currentSrc;
    // 元数据没到之前分不出有没有画面。
    if (url !== "" && element.readyState >= 1 && !rules.isIgnored(url, pageUrl(), false)) {
      offer({
        t: "media",
        url,
        // 只有声音的 <video> 没有画面尺寸。
        kind: state.tag === "video" && state.videoWidth > 0 ? "video" : "audio",
        width: positive(state.videoWidth),
        height: positive(state.videoHeight),
        durationMs,
        protected: state.encrypted,
      });
      if (hints.titles.length > 0 && state.title && owned.listed({ url })) {
        once({ t: "resource", url, title: state.title.slice(0, MAX_TITLE) });
      }
    }
    const pair = pairOf({
      bindings: state.bindings,
      seen: (address) => seen.get(key(address)),
      key,
      owned: (address) => ownerOf(address) !== null,
    });
    if (!pair) return;
    for (const { url } of [pair.video, pair.audio]) remember(paired, trackKey(url), url);
    once(pairMessage(pair, { ...state, durationMs }));
  };
  const tracker = new MediaTracker({ send: ({ elements }) => elements.forEach(describe) });

  // -- DOM --

  const domHits = new Map<string, true>();
  let ruleTimer: number | undefined;
  const runDomRules = (): void => {
    ruleTimer = undefined;
    const url = pageUrl();
    const entries = rules.domRules(url);
    const fresh: DomRuleHit[] = [];
    for (const entry of entries) {
      const rule = { ruleId: entry.rule.id, selector: entry.selector, attr: entry.attr };
      for (const hit of runDomRule(rule, (element) => tracker.keyOf(element))) {
        const signature = `${hit.ruleId}\0${hit.value}`;
        if (domHits.has(signature)) continue;
        remember(domHits, signature, true);
        fresh.push(hit);
      }
    }
    if (fresh.length > 0) publish(domMessages(rules, entries, fresh, url));
  };

  const scanner = new DomScanner({
    context: { classify: (url) => rules.classify(url), sniffImages: false, keyOf: (element) => tracker.keyOf(element) },
    limit: SNIFF_MAX_RESOURCES_DEFAULT,
    ignored: (url) => rules.isIgnored(url, pageUrl(), false) !== null,
    report: offer,
    // 页面内嵌状态里的 DASH 赶不上任何请求。
    script: (element) => {
      const text = element.textContent ?? "";
      if (!/"base(?:Url|_url)"/.test(text) || !text.includes('"video"')) return;
      const manifest = parseDashJsonText(text, location.href);
      if (manifest && manifest.video.length > 0) publish(manifestTracks(manifest, location.href));
    },
    changed: () => {
      ruleTimer ??= window.setTimeout(runDomRules, DOM_RULE_MS);
    },
  });

  // -- 钩子 --

  /** 告诉钩子换了页面：它按页面去重，不换代就不会再报同一个地址。 */
  const configure = (): void => {
    const detail = encode({
      sniff: true,
      floatButton: false,
      bodyWatch: rules.bodyWatchers(pageUrl()).map(({ rule, url, host, pathRegex }) => ({ ruleId: rule.id, url, host, pathRegex })),
      // 没有配置时钩子自带的就是随包规则。
      classify: config === null ? undefined : rules.classifyRules(),
      sid: "app",
      nav: navigation,
    });
    document.dispatchEvent(new CustomEvent(EV_CONFIG, { detail }));
  };

  const report = (detail: ReportDetail): void => {
    switch (detail.t) {
      case "resource": {
        // 只在接口返回里出现、页面没有请求过的地址多半是推荐列表。
        if (detail.via === "json") return;
        const url = absolute(detail.url);
        const size = positive(detail.size);
        remember(seen, key(url), { url, mime: detail.mime, size });
        const message = responseMessage(rules, url, detail.mime, size, pageUrl());
        if (message && owned.listed(message)) send(message);
        return;
      }
      case "hls": {
        const { children, segmentDirs, variants = [], protected: drm } = detail.playlist;
        const url = absolute(detail.url);
        for (const item of [...children, ...segmentDirs].slice(0, MAX_REMEMBERED)) remember(playlists, item, url);
        const best = variants.reduce<(typeof variants)[number] | undefined>(
          (found, item) => ((item.height ?? 0) > (found?.height ?? 0) ? item : found),
          undefined,
        );
        send({
          t: "hls",
          url,
          children: children.slice(0, MAX_DIRS),
          segmentDirs: segmentDirs.slice(0, MAX_DIRS),
          width: best?.width,
          height: best?.height,
          protected: drm === true,
        });
        return;
      }
      case "manifest":
        publish(manifestMessages(rules, detail.manifest, absolute(detail.manifestUrl), pageUrl()));
        return;
      case "body":
        if (typeof detail.text === "string") publish(bodyMessages(rules, absolute(detail.url), detail.text, pageUrl()));
        return;
      case "blob":
        if (detail.blobUrl.startsWith("blob:") && isWeb(detail.url)) {
          remember(blobs, detail.blobUrl, detail.url);
          tracker.setBlobSource(detail.blobUrl, detail.url);
        }
        return;
      case "swScope":
        if (isWeb(detail.scope)) once({ t: "sw", scope: detail.scope });
        return;
      case "pageUrl":
        if (!isPageChange(detail.kind, detail.from, location.href)) return;
        navigation++;
        for (const known of [sent, seen, owned, paired, playlists, domHits]) known.clear();
        if (top) send({ t: "page" });
        scanner.reset();
        applyHints();
        tracker.resetForNavigation();
        configure();
        ruleTimer ??= window.setTimeout(runDomRules, DOM_RULE_MS);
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
  // 这两个事件不冒泡，在捕获阶段收。
  document.addEventListener(EV_MEDIA, (event) => {
    const detail = decodeDetail((event as CustomEvent).detail) as MediaDetail | null;
    if (!detail || !Array.isArray(detail.sourceBuffers)) return;
    tracker.applyBinding(detail.elementless ? null : event.composedPath()[0], detail);
  }, true);
  document.addEventListener(EV_SHADOW, (event) => {
    const host = event.composedPath()[0];
    if (!(host instanceof Element)) return;
    tracker.observeShadowHost(host);
    scanner.observeHost(host);
  }, true);

  document.addEventListener("contextmenu", (event) => {
    const media = event.composedPath().find((node) => node instanceof HTMLMediaElement);
    if (!(media instanceof HTMLMediaElement)) return;
    const url = resolve(media.currentSrc);
    if (isWeb(url)) send({ t: "press", url });
  }, true);

  if (config?.floatButton === true) {
    const float = new FloatButton({
      videos: () => tracker.list(),
      excluded: (element) => tracker.isFloatExcluded(element),
      insets: () => hints.insets,
      tap: (element) => {
        const source = resolve(element.currentSrc);
        send({
          t: "tap",
          // 正在用的可能是没选中的编码：给实际上报过的地址，界面才认得出那一项。
          urls: tapUrls(owned.of(source) ?? source, states.get(element)?.bindings ?? [], (url) =>
            ownerOf(url) ?? paired.get(trackKey(url)) ?? null,
          ),
        });
      },
    });
    tracker.subscribe(float.update);
  }

  if (!rules.hooksOff(location.href)) {
    start();
    configure();
  }
  connectFiles(shell, send);

  const ready = (): void => {
    tracker.start();
    applyHints();
    scanner.start(document);
  };
  if (document.readyState === "loading") {
    if (document.documentElement) tracker.start();
    document.addEventListener("DOMContentLoaded", ready, { once: true });
  } else {
    ready();
  }
}

try {
  if (globalThis.fluxdownPage) connect(globalThis.fluxdownPage, typeof fluxdownConfig === "undefined" ? null : fluxdownConfig);
} catch {
  // 网页必须照常打开。
}
