// DOM 扫描：初次扫描加节流的 MutationObserver，连开放的 shadow root；去重、有上限。

import { checkElement, type ScanContext } from "../../../fluxDown/page/dom-scan";
import { isWeb } from "./tracks";
import type { MediaMessage, ResourceMessage } from "./stages";

const FLUSH_MS = 500;
/** 积压的改动节点超过它就整页重扫，不逐个记。 */
const MAX_PENDING = 500;
const SCANNED: Record<string, true> = { VIDEO: true, AUDIO: true, SOURCE: true, TRACK: true, A: true, EMBED: true, OBJECT: true };
/** 认不出类型的链接、图片、字幕与磁力链接外壳不收。 */
const LISTED: Record<string, true> = {
  video: true,
  audio: true,
  stream: true,
  document: true,
  archive: true,
  program: true,
  torrent: true,
};
const OBSERVED: MutationObserverInit = {
  childList: true,
  subtree: true,
  attributes: true,
  attributeFilter: ["src", "href", "data"],
};

export interface DomScanOptions {
  context: ScanContext;
  /** 单页上报的资源条数上限。 */
  limit: number;
  ignored(url: string): boolean;
  report(message: MediaMessage | ResourceMessage): void;
  /** 每个内嵌脚本交一次。 */
  script(element: HTMLScriptElement): void;
  /** 扫过一批改动之后。 */
  changed(): void;
}

export class DomScanner {
  private readonly seen = new Set<string>();
  private readonly observed = new WeakSet<Node>();
  private readonly scripts = new WeakSet<Element>();
  private readonly pending = new Set<Element>();
  private observer: MutationObserver | null = null;
  private timer: number | undefined;
  private rescan = false;
  private root: Document | null = null;

  constructor(private readonly options: DomScanOptions) {}

  /** DOM 解析完后调用一次。 */
  start(root: Document): void {
    if (this.root) return;
    this.root = root;
    this.observer = new MutationObserver((records) => this.record(records));
    this.observe(root);
    this.visit(root);
    this.options.changed();
  }

  /** 页面给已连接的元素挂了 shadow root。 */
  observeHost(host: Element): void {
    const shadow = host.shadowRoot;
    if (!this.root || !shadow || this.observed.has(shadow)) return;
    this.observe(shadow);
    this.visit(shadow);
  }

  /** 单页应用换了页面：重新计数。旧页面的节点不重扫。 */
  reset(): void {
    this.seen.clear();
    this.pending.clear();
    this.rescan = false;
  }

  private observe(node: Node): void {
    this.observed.add(node);
    this.observer?.observe(node, OBSERVED);
  }

  private record(records: MutationRecord[]): void {
    for (const record of records) {
      if (record.type === "attributes") this.pending.add(record.target as Element);
      else for (const node of record.addedNodes) if (node.nodeType === 1) this.pending.add(node as Element);
    }
    if (this.pending.size > MAX_PENDING) {
      this.rescan = true;
      this.pending.clear();
    }
    if (this.timer === undefined && (this.rescan || this.pending.size > 0)) {
      this.timer = window.setTimeout(() => this.flush(), FLUSH_MS);
    }
  }

  private flush(): void {
    this.timer = undefined;
    if (this.rescan) {
      this.rescan = false;
      if (this.root) this.visit(this.root);
    } else {
      for (const node of this.pending) {
        this.check(node);
        this.visit(node);
      }
    }
    this.pending.clear();
    this.options.changed();
  }

  private visit(root: ParentNode): void {
    for (const element of root.querySelectorAll("*")) this.check(element);
  }

  private check(element: Element): void {
    const shadow = element.shadowRoot;
    if (shadow && !this.observed.has(shadow)) {
      this.observe(shadow);
      this.visit(shadow);
    }
    const tag = element.tagName.toUpperCase();
    if (tag === "SCRIPT") {
      if (!this.scripts.has(element)) {
        this.scripts.add(element);
        this.options.script(element as HTMLScriptElement);
      }
      return;
    }
    if (!SCANNED[tag] || this.seen.size >= this.options.limit) return;
    for (const resource of checkElement(element, "dom-scan", this.options.context)) {
      const { url, type, mimeType } = resource;
      if (this.seen.size >= this.options.limit) return;
      if (!isWeb(url) || this.seen.has(url) || type === "image" || mimeType?.startsWith("image/")) continue;
      // 嵌入对象靠作者声明的 MIME 归类。
      if (!LISTED[type] && !(type === "other" && mimeType)) continue;
      if (this.options.ignored(url)) continue;
      this.seen.add(url);
      // 播放元素的地址常常没有扩展名，带上元素种类外壳才认得出。
      if ((type === "video" || type === "audio") && !mimeType) this.options.report({ t: "media", url, kind: type });
      else this.options.report({ t: "resource", url, mime: mimeType });
    }
  }
}
