// 嗅探规则：向本机主机取官方、社区与插件规则，存在浏览器目录里，交给外壳。取不到时用已存的，再没有就用脚本自带的。
// 只在用过浏览器之后读写与请求；主机自己有缓存与退避，这里不定时轮询。
import { exists, readFile, rename, writeFile } from "fs/promises";
import { untracked } from "nsh";
import process from "process";
import { bridge, native } from "../../../bridge";
import type { RulePackStore, RulePack, RevocationDoc } from "../../../shared/sniffRules";
import { applyReply, effectiveOfficialPack } from "../../../shared/sniffRules";
import { prefs, type SessionRpc } from "../../../store";
import { logFailure } from "../../../store/log";
import { configText, snifferConfig } from "./config";

/** 「视频上的下载按钮」与「社区嗅探规则」，只在这部手机上，默认都开。 */
export const VIDEO_BUTTON = "mobile.browser_video_button";
export const COMMUNITY_RULES = "mobile.browser_community_rules";

/** 进入浏览器时，距上次取官方与社区规则超过这么久才再问主机。插件规则每次都问，主机在本机。 */
export const STALE_MS = 60 * 60 * 1000;

const FILE = `${process.dataDir}/browser/rules.json`;
const PARTIAL = `${FILE}.new`;

type Held = RulePackStore & { fetchedAt?: number };

let held: Promise<Held> | undefined;
/** 上次交给外壳的配置；null 表示还没交过，或没交成。 */
let sent: string | null = null;

const current = (): Promise<Held> => (held ??= read());

async function read(): Promise<Held> {
  try {
    if (!(await exists(FILE))) return {};
    const data: unknown = JSON.parse(await readFile(FILE, "utf8"));
    return typeof data === "object" && data !== null && !Array.isArray(data) ? (data as Held) : {};
  } catch (error) {
    logFailure(bridge, "browser.rules.read", error);
    return {};
  }
}

async function save(rules: Held): Promise<void> {
  try {
    await writeFile(PARTIAL, JSON.stringify(rules));
    await rename(PARTIAL, FILE);
  } catch (error) {
    logFailure(bridge, "browser.rules.write", error);
  }
}

/** 按手上的规则与当前开关配置外壳；内容没变就不发。 */
export async function applyRules(): Promise<void> {
  const rules = await current();
  const text = untracked(() =>
    configText(
      snifferConfig(rules, {
        communityEnabled: prefs.get(COMMUNITY_RULES, true),
        floatButton: prefs.get(VIDEO_BUTTON, true),
      }),
    ),
  );
  if (text === sent) return;
  sent = text;
  try {
    await native.browser.configure({ sniffer: text });
  } catch (error) {
    sent = null;
    logFailure(bridge, "browser.configure", error);
  }
}

/** `rpc` 是本机主机的。返回 true 表示主机还在后台拉取，过一会儿值得再问一次。 */
export async function refreshRules(rpc: SessionRpc, force = false): Promise<boolean> {
  const before = await current();
  const now = Date.now();
  const stale =
    force || (!before.official && !before.community && !before.revocations) || now - (before.fetchedAt ?? 0) >= STALE_MS;
  const [official, plugin] = await Promise.allSettled([
    stale
      ? rpc.agent.sniffRules.query({
          have: {
            official: effectiveOfficialPack(before.official).sequence,
            community: before.community?.sequence,
            revocations: before.revocations?.sequence,
          },
        })
      : Promise.resolve(null),
    rpc.daemon.plugin.sniffRules(),
  ]);
  if (official.status === "rejected") logFailure(bridge, "agent.sniffRules.query", official.reason);
  if (plugin.status === "rejected") logFailure(bridge, "daemon.plugin.sniffRules", plugin.reason);
  const remote = official.status === "fulfilled" ? official.value : null;
  const local = plugin.status === "fulfilled" ? plugin.value : null;
  const { next, changed, problems } = applyReply(
    before,
    {
      official: remote?.official as RulePack | null | undefined,
      community: remote?.community as RulePack | null | undefined,
      revocations: remote?.revocations as RevocationDoc | null | undefined,
      plugin: local?.pack as RulePack | null | undefined,
      pluginSequence: local?.sequence,
      pluginEpoch: local?.epoch || undefined,
    },
    true,
  );
  for (const { code, tier } of problems) logFailure(bridge, `browser.rules.${tier}`, new Error(code));
  if (changed || remote) {
    const after: Held = remote ? { ...next, fetchedAt: now } : next;
    held = Promise.resolve(after);
    await save(after);
  }
  await applyRules();
  return remote?.status.refreshing === true;
}
