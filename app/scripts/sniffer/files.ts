// 引擎自己取不到的下载：网页在内存里生成的文件（`blob:`、`data:`）、提交表单换来的文件与
// Service Worker 拼出来的文件。外壳要本页链接时也从这里答。
//
// 外壳得知网页发起下载后，用 `take` 找到持有内容的网页，再用 `read` 一段一段取走。收发的形状见
// `app/android/core` 的 `PageFileReply`；网页可以伪造这里发出的一切，但得到的也只是它自己的内容。

import { collectLinks } from "../../../fluxDown/page/dom-scan";
import { maskAsNative } from "../../../fluxDown/page/native-mask";
import { linkReplies, takeFromWorker, type WorkerTake } from "./page-fetch";

export interface Shell {
  postMessage(message: string | ArrayBuffer): void;
  addEventListener(type: "message", listener: (event: MessageEvent) => void): void;
}

type Command =
  | { t: "take"; id: number; url: string; form: boolean }
  | { t: "read"; id: number; offset: number; length: number; binary: boolean }
  | { t: "drop"; id: number }
  | { t: "links"; id: number };

interface PostedForm {
  type: string;
  data: FormData;
}

/** 二进制分段的开头：编号（u32）与位置（f64）。 */
const HEADER = 12;
/** 文字消息用它开头，外壳不用解析就能与其他上报分开。 */
const PREFIX = "file:";
/** 网页点完下载往往立刻作废地址，内容要留到外壳来取。 */
const KEEP_REVOKED_MS = 60_000;
const MAX_REMEMBERED = 32;
/** 与外壳一条消息的上限留出余量；更大的表单由网页自己再提交一次。 */
const MAX_FORM = 32 * 1024;

const URLENCODED = "application/x-www-form-urlencoded";
const MULTIPART = "multipart/form-data";

// 先取下原方法：网页之后改写它们不影响取文件。
const createUrl = URL.createObjectURL;
const revokeUrl = URL.revokeObjectURL;
const request = globalThis.fetch;
const later = globalThis.setTimeout;
const cancel = globalThis.clearTimeout;
const after = (run: () => void, ms: number): (() => void) => {
  const timer = later(run, ms);
  return () => cancel(timer);
};
const encode = JSON.stringify;
const decode = JSON.parse;
const { slice, arrayBuffer } = Blob.prototype;
const attribute = Element.prototype.getAttribute;
/** 沙箱里的框架读取 `navigator.serviceWorker` 会抛错。 */
const workers = (() => {
  try {
    const container = navigator.serviceWorker;
    return container && { container, registration: container.getRegistration };
  } catch {
    return undefined;
  }
})();
// 没有被接管的页面（首次访问尚未 claim、强制刷新）请求走网络，不经过 Worker。
const workerScope = async (): Promise<string | undefined> =>
  workers?.container.controller
    ? ((await Reflect.apply(workers.registration, workers.container, [])) as ServiceWorkerRegistration | undefined)?.scope
    : undefined;

/** 只留最近的几个。 */
function remember<T>(known: Map<string, T>, key: string, value: T): void {
  known.delete(key);
  known.set(key, value);
  if (known.size > MAX_REMEMBERED) known.delete(known.keys().next().value as string);
}

function define(owner: object, name: string, original: unknown, value: unknown): void {
  maskAsNative(value, original);
  Object.defineProperty(owner, name, { value, writable: true, enumerable: true, configurable: true });
}

function blobOfData(url: string): Blob {
  const comma = url.indexOf(",");
  const head = url.slice("data:".length, comma);
  const body = decodeURIComponentLoose(url.slice(comma + 1));
  const base64 = /;\s*base64\s*$/i.test(head);
  const text = base64 ? atob(body.replace(/\s/g, "")) : body;
  return new Blob([Uint8Array.from(text, (char) => char.charCodeAt(0))], { type: head.replace(/;\s*base64\s*$/i, "") });
}

/** 每个 `%XX` 是一个字节，其余字符按 UTF-8；结果的每个字符是一个字节。 */
function decodeURIComponentLoose(text: string): string {
  return unescape(text.replace(/[^\x00-\x7f]+/g, encodeURIComponent));
}

function base64Of(bytes: Uint8Array): string {
  let text = "";
  for (let at = 0; at < bytes.length; at += 8192) text += String.fromCharCode(...bytes.subarray(at, at + 8192));
  return btoa(text);
}

/** 旧网页的表单用网页自己的编码；借链接的查询部分让浏览器编码。 */
function formEncode(text: string): string {
  const ascii = text.replace(/\r\n|\r|\n/g, "\r\n").replace(/[\x00-\x7f]/g, (char) => {
    if (/[A-Za-z0-9*._-]/.test(char)) return char;
    return char === " " ? "+" : `%${char.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")}`;
  });
  const link = document.createElement("a");
  link.href = `https://form.invalid/?${ascii}`;
  return link.search.slice(1);
}

const textOf = (value: FormDataEntryValue): string => (typeof value === "string" ? value : value.name);

const urlencoded = (data: FormData): string =>
  [...data].map(([name, value]) => `${formEncode(name)}=${formEncode(textOf(value))}`).join("&");

function submitAgain(url: string, { type, data }: PostedForm): Promise<Response> {
  const init: RequestInit = { method: "POST", credentials: "include", body: data };
  if (type === URLENCODED) {
    init.body = urlencoded(data);
    init.headers = { "Content-Type": URLENCODED };
  } else if (type !== MULTIPART) {
    init.body = [...data].map(([name, value]) => `${name}=${textOf(value)}\r\n`).join("");
    init.headers = { "Content-Type": "text/plain" };
  }
  return request(url, init);
}

/** 在嗅探钩子装好之后调用。`send` 发送普通上报。 */
export function connectFiles(shell: Shell, send: (message: Record<string, unknown>) => void): void {
  const post = shell.postMessage.bind(shell);
  const blobs = new Map<string, Blob>();
  const names = new Map<string, string>();
  const forms = new Map<string, PostedForm>();
  const submitters = new WeakMap<HTMLFormElement, HTMLElement | null>();
  /** 外壳正在取的。 */
  const taken = new Map<number, Blob>();

  // -- 内存里的文件 --

  const hookedCreate = URL.createObjectURL;
  const create = (source: Blob | MediaSource): string => {
    const url = Reflect.apply(hookedCreate, URL, [source]) as string;
    // 地址作废之前浏览器自己也留着内容，这里不多占。
    if (source instanceof Blob) blobs.set(url, source);
    return url;
  };
  define(URL, "createObjectURL", createUrl, create);
  const hookedRevoke = URL.revokeObjectURL;
  define(URL, "revokeObjectURL", revokeUrl, (url: string): void => {
    Reflect.apply(hookedRevoke, URL, [url]);
    if (blobs.has(url)) later(() => blobs.delete(url), names.has(url) ? KEEP_REVOKED_MS : 3000);
  });

  // -- 链接上写的文件名 --

  /** 点链接下载之前调用。WebView 不告诉外壳 `download` 里的名字，太长的 `data:` 地址也会丢掉。 */
  const following = (link: HTMLAnchorElement): void => {
    const name = Reflect.apply(attribute, link, ["download"]) as string | null;
    const { href } = link;
    if (name === null || href === "") return;
    if (/^data:/i.test(href)) {
      const written = Reflect.apply(attribute, link, ["href"]) as string;
      const url = create(blobOfData(href));
      remember(names, url, name);
      link.href = url;
      later(() => {
        if (link.href === url) link.setAttribute("href", written);
        URL.revokeObjectURL(url);
      }, 0);
    } else {
      remember(names, href, name);
      // 名字为空也报：有 `download` 属性就说明这是下载链接。
      if (/^https?:/i.test(href)) send({ t: "name", url: href, name });
    }
  };
  const follow = (link: HTMLAnchorElement): void => {
    try {
      following(link);
    } catch {
      // 网页照常处理这次点击。
    }
  };
  window.addEventListener("click", (event) => {
    const link = event.composedPath().find((node) => node instanceof HTMLAnchorElement);
    if (link instanceof HTMLAnchorElement) follow(link);
  }, true);
  // 没有放进网页的链接，点击事件到不了上面。
  const anchor = HTMLAnchorElement.prototype;
  const { click, dispatchEvent } = anchor;
  define(anchor, "click", click, {
    click(this: HTMLAnchorElement): void {
      if (this instanceof HTMLAnchorElement && !this.isConnected) follow(this);
      Reflect.apply(click, this, []);
    },
  }.click);
  define(anchor, "dispatchEvent", dispatchEvent, {
    dispatchEvent(this: HTMLAnchorElement, event: Event): boolean {
      if (event instanceof MouseEvent && event.type === "click" && !this.isConnected) follow(this);
      return Reflect.apply(dispatchEvent, this, [event]) as boolean;
    },
  }.dispatchEvent);

  // -- 提交的表单 --

  window.addEventListener("submit", (event) => {
    if (event.target instanceof HTMLFormElement) submitters.set(event.target, event.submitter);
  }, true);
  // 真正提交时才触发，网页临时填的字段都在里面。
  window.addEventListener("formdata", (event) => {
    try {
      const form = event.target;
      if (!(form instanceof HTMLFormElement)) return;
      const submitter = submitters.get(form) ?? null;
      submitters.delete(form);
      const setting = (name: string): string =>
        (submitter && (Reflect.apply(attribute, submitter, [`form${name}`]) as string | null)) ??
        (Reflect.apply(attribute, form, [name]) as string | null) ??
        "";
      if (setting("method").trim().toLowerCase() !== "post") return;
      const target = new URL(setting("action") || document.URL, document.baseURI);
      target.hash = "";
      if (!/^https?:$/.test(target.protocol)) return;
      const enctype = setting("enctype").trim().toLowerCase();
      const type = enctype === MULTIPART || enctype === "text/plain" ? enctype : URLENCODED;
      const data = new FormData();
      for (const [name, value] of event.formData) data.append(name, value);
      remember(forms, target.href, { type, data });
      const body = type === URLENCODED ? urlencoded(data) : null;
      send({ t: "form", url: target.href, body: body !== null && body.length <= MAX_FORM ? body : null });
    } catch {
      // 表单照常提交。
    }
  });

  // -- 外壳来取 --

  const reply = (message: Record<string, unknown>): void => post(PREFIX + encode(message));

  const find = async (url: string, form: boolean, pending: () => void): Promise<WorkerTake> => {
    const named = (blob: Blob): { blob: Blob; name: string } => ({
      blob,
      name: names.get(url) || (blob instanceof File ? blob.name : ""),
    });
    if (form) {
      const posted = forms.get(url);
      if (posted === undefined) return null;
      const response = await submitAgain(url, posted);
      return response.ok ? named(await response.blob()) : null;
    }
    if (/^https?:/i.test(url)) {
      const found = await takeFromWorker({ href: location.href, scope: workerScope, fetch: request, after }, url, pending);
      // 响应头里的名字优先于链接上写的。
      return found && "blob" in found ? { blob: found.blob, name: found.name || names.get(url) || "" } : found;
    }
    // 在 Worker 里生成的地址没有经过上面的钩子。
    return named(blobs.get(url) ?? (await (await request(url)).blob()));
  };

  const run = async (command: Command): Promise<void> => {
    const { id } = command;
    switch (command.t) {
      case "take": {
        const found = await find(command.url, command.form, () => reply({ t: "pending", id }));
        if (found === null || !("blob" in found)) {
          // 带 `unknown` 是本框架判断不了。
          reply({ t: "missing", id, ...found });
          return;
        }
        const { blob, name } = found;
        taken.set(id, blob);
        reply({ t: "found", id, size: blob.size, name, mime: blob.type });
        return;
      }
      case "links":
        for (const message of linkReplies(id, collectLinks())) post(message);
        return;
      case "read": {
        const blob = taken.get(id);
        if (blob === undefined) {
          reply({ t: "missing", id });
          return;
        }
        const { offset, length } = command;
        const part = Reflect.apply(slice, blob, [offset, offset + length]) as Blob;
        const bytes = new Uint8Array((await Reflect.apply(arrayBuffer, part, [])) as ArrayBuffer);
        if (!command.binary) {
          reply({ t: "bytes", id, offset, data: base64Of(bytes) });
          return;
        }
        const framed = new Uint8Array(HEADER + bytes.length);
        const head = new DataView(framed.buffer);
        head.setUint32(0, id);
        head.setFloat64(4, offset);
        framed.set(bytes, HEADER);
        post(framed.buffer);
        return;
      }
      case "drop":
        taken.delete(id);
    }
  };

  shell.addEventListener("message", ({ data }) => {
    if (typeof data !== "string") return;
    const command = decode(data) as Command;
    run(command).catch(() => reply({ t: "missing", id: command.id }));
  });
  // 外壳收到第一条消息之后才能回话。
  reply({ t: "ready" });
}
