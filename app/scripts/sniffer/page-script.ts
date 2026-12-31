// 插件页面脚本的运行时。外壳对每条脚本拼成
// `((fluxdownMeta,fluxdownRun)=>{…运行时…})(元数据, function(fluxdown){ 插件源码 })`，
// 在文档开始时注入（隔离环境或网页环境）。`fluxdown` 与扩展的是同一个实现。

import { createFluxdown, type Fluxdown } from "../../../fluxDown/background/page-scripts/runtime-core";
import { MAX_MESSAGE_BYTES, type BridgeRequest, type BridgeResponse } from "../../../fluxDown/background/page-scripts/wire";
import { matchesPage } from "./match-pattern";

export interface ScriptMeta {
  identity: string;
  scriptId: string;
  version: string;
  world: "isolated" | "main";
  matches: string[];
  excludeMatches: string[];
  runAt: "document_start" | "document_end" | "document_idle";
  allFrames: boolean;
}

/** 隔离环境里外壳注册的消息对象。 */
export interface ScriptChannel {
  postMessage(message: string): void;
  addEventListener(type: "message", listener: (event: MessageEvent) => void): void;
}

declare global {
  var fluxdownScripts: ScriptChannel | undefined;
}
/** 外壳包在运行时外面的两个参数。 */
declare const fluxdownMeta: ScriptMeta;
declare const fluxdownRun: (this: typeof globalThis, fluxdown: Readonly<Fluxdown> | undefined) => void;

/** `document_idle` 最迟等到解析完之后这么久，不被一张迟迟不来的图片拖住。 */
const IDLE_MS = 200;

/** 在运行插件代码与网页脚本之前取下原方法。 */
const encode = JSON.stringify;
const decode = JSON.parse;
const later = globalThis.setTimeout;
const Encoder = TextEncoder;
const report = console.error.bind(console);

/** 经 `channel` 调用宿主；同一环境里的几条脚本共用它，序号从随机处起，答复不会认错。 */
function connect(channel: ScriptChannel): (message: BridgeRequest) => Promise<unknown> {
  const post = channel.postMessage.bind(channel);
  const waiting = new Map<number, (reply: unknown) => void>();
  let next = Math.floor(Math.random() * 2 ** 40);
  channel.addEventListener("message", ({ data }) => {
    if (typeof data !== "string") return;
    const { c, r } = decode(data) as { c: number; r: BridgeResponse };
    const answer = waiting.get(c);
    waiting.delete(c);
    answer?.(r);
  });
  return (message) =>
    // 不用 Promise.withResolvers：旧的系统 WebView 没有。
    new Promise((answer) => {
      // 外壳丢掉超长的消息，不会有答复。
      if (new Encoder().encode(encode(message)).length > MAX_MESSAGE_BYTES) {
        answer({ ok: false, error: "message too large" });
        return;
      }
      waiting.set(++next, answer);
      post(encode({ c: next, m: message }));
    });
}

function api(): Readonly<Fluxdown> | undefined {
  const channel = globalThis.fluxdownScripts;
  if (fluxdownMeta.world !== "isolated" || !channel) return undefined;
  const { identity, scriptId, version } = fluxdownMeta;
  // 令牌用不上：外壳按哪个环境的监听器收到认定来源插件。
  const fluxdown = createFluxdown({ identity, scriptId, version, token: "" }, connect(channel));
  // 与扩展一致：同一插件的几条脚本共用环境，后装的覆盖先装的。
  Object.defineProperty(globalThis, "fluxdown", { value: fluxdown, enumerable: true, writable: false, configurable: true });
  return fluxdown;
}

function run(): void {
  const { matches, excludeMatches, allFrames, runAt, identity, scriptId } = fluxdownMeta;
  if ((!allFrames && window !== window.top) || !matchesPage(location.href, matches, excludeMatches)) return;
  const fluxdown = api();
  const plugin = fluxdownRun;
  let done = false;
  const execute = (): void => {
    if (done) return;
    done = true;
    try {
      plugin.call(globalThis, fluxdown);
    } catch (error) {
      report(`[FluxDown] 页面脚本出错：${identity}/${scriptId}`, error);
    }
  };
  if (runAt === "document_start") return execute();
  const parsed = (): void => {
    if (runAt === "document_end") return execute();
    if (document.readyState !== "complete") window.addEventListener("load", execute, { once: true });
    later(execute, IDLE_MS);
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", parsed, { once: true });
  else parsed();
}

try {
  run();
} catch (error) {
  report("[FluxDown] 页面脚本没有运行", error);
}
