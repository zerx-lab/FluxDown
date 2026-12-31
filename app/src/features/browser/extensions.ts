// 内置浏览器里跟着插件与规则走的两样：嗅探规则与插件页面脚本。用过浏览器之后才读文件、问主机，空闲时不轮询。
import { effect, signal, untracked } from "nsh";
import { bridge, LOCAL_HOST_ID } from "../../bridge";
import { prefs, session } from "../../store";
import { logFailure } from "../../store/log";
import { applyRules, COMMUNITY_RULES, refreshRules, VIDEO_BUTTON } from "./rules/sync";
import { onLocal } from "./scripts/local";
import { noticePlugins, syncScripts } from "./scripts/sync";

/** 第一张网页最多为首次下发等这么久。 */
const READY_TIMEOUT_MS = 2000;
/** 主机还在后台拉取规则时，过这么久补问一次。 */
const FOLLOW_UP_MS = 10_000;

const used = signal(false);
let running: Promise<void> | null = null;
let again = false;
let forced = false;
let followUp: ReturnType<typeof setTimeout> | undefined;
let first: Promise<void> | undefined;

/** 向本机主机重新取一遍；进行中再次调用时，在它之后再取一次。`force` 时不看上次取规则的时间。 */
export function syncExtensions(force = false): Promise<void> {
  again = true;
  forced ||= force;
  running ??= drain();
  return running;
}

async function drain(): Promise<void> {
  while (again) {
    const force = forced;
    again = false;
    forced = false;
    try {
      await onLocal(async (rpc) => {
        const [, refreshing] = await Promise.all([syncScripts(rpc), refreshRules(rpc, force)]);
        if (refreshing && !force) {
          followUp ??= setTimeout(() => {
            followUp = undefined;
            void syncExtensions(true);
          }, FOLLOW_UP_MS);
        }
      });
    } catch (error) {
      logFailure(bridge, "browser.extensions", error);
    }
  }
  running = null;
}

/** 浏览器开第一张网页之前：手上的规则与同意过的脚本先交给外壳。不拒绝。 */
export function extensionsReady(): Promise<void> {
  used.set(true);
  first ??= new Promise((resolve) => {
    const timer = setTimeout(resolve, READY_TIMEOUT_MS);
    void Promise.allSettled([applyRules(), syncExtensions()]).then(() => {
      clearTimeout(timer);
      resolve();
    });
  });
  return first;
}

/** 又一次进入浏览器；第一次进入由 `extensionsReady` 处理。 */
export function enterExtensions(): void {
  if (first !== undefined) void syncExtensions();
}

export function installExtensions(): void {
  // 当前主机是本机时，插件一变立即处理。别的主机上的插件与这里无关。
  effect(() => {
    if (!used() || session.hostId() !== LOCAL_HOST_ID) return;
    const plugins = session.current().data.daemonField("plugins");
    if (plugins === undefined) return;
    untracked(() => {
      void noticePlugins(plugins);
      void syncExtensions();
    });
  });
  effect(() => {
    prefs.get(COMMUNITY_RULES, true);
    prefs.get(VIDEO_BUTTON, true);
    if (used()) untracked(() => void applyRules());
  });
}
