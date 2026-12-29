// 一个订阅源的编辑：每次改动写回整份配置，失败时恢复原值并记下原因。
// `daemon.rss.updateSource` 要带齐全部字段，所以写入排队，后一次带上前一次的结果。
import type { Accessor } from "nsh";
import { batch, computed, signal, untracked } from "nsh";
import { t, translate } from "../../i18n";
import type { RssSourceDto } from "../../shared/protocol";
import type { SourceForm } from "../../shared/rss";
import { buildSourceInput, initialSourceForm, sourceDisplayName } from "../../shared/rss";
import { lostRequestText, type PageHost, toast, usePageLeave } from "../../shell";
import { hostFailure } from "./text";

/** 主机接受后、快照推到之前，界面继续显示新值的时间。 */
const CONFIRM_MS = 2000;

/** 可以修改的各项与它们的名称。 */
const LABELS = {
  providerId: "rssProviderLabel",
  providerConfig: "rssProviderConfigLabel",
  name: "rssNameLabel",
  url: "appRssUrl",
  saveDir: "rssSaveDirLabel",
  include: "rssTabFilter",
  exclude: "rssTabFilter",
  sizeMin: "rssTabFilter",
  sizeMax: "rssTabFilter",
  useRegex: "rssTabFilter",
  smartEpisode: "rssTabFilter",
  cookies: "rssCookiesLabel",
  userAgent: "rssUserAgentLabel",
  proxyUrl: "rssProxyLabel",
  maxPerFetch: "rssMaxPerFetchLabel",
  interval: "appRssInterval",
  queueId: "rssQueueLabel",
  enabled: "rssEnabledLabel",
  autoDownload: "rssAutoDownloadLabel",
  startPaused: "rssStartPausedLabel",
  sendReferer: "rssSendRefererLabel",
  notifyOnDownload: "rssNotifyLabel",
} as const satisfies Partial<Record<keyof SourceForm, string>>;

type SourceKey = keyof typeof LABELS;
export type SourcePatch = Partial<Pick<SourceForm, SourceKey>>;

export interface SourceEditor {
  /** 主机上的订阅源；已被删除时为 `undefined`。 */
  source: Accessor<RssSourceDto | undefined>;
  /** 主机上的配置加上还没写回的改动。 */
  form: Accessor<SourceForm>;
  /** 某项最近一次没有保存成功的原因；再次修改后消失。 */
  error: (key: keyof SourceForm) => string | null;
  /** 返回是否保存成功；不拒绝。 */
  save: (patch: SourcePatch) => Promise<boolean>;
}

/** 在组件体内调用。离开这一页后仍会把改动存完，没存成时用提示条说明。 */
export function useSourceEditor(host: PageHost, sourceId: string): SourceEditor {
  const edits = signal<SourcePatch>({});
  const errors = signal<Partial<Record<keyof SourceForm, string>>>({});
  const stored = () => host.data.daemonField("rssSources")?.find((source) => source.sourceId === sourceId);
  const read = (): SourceForm => ({ ...initialSourceForm(stored() ?? null), ...edits() });
  /** 每一项最后由哪次改动写入。 */
  const owners = new Map<string, SourcePatch>();
  let tail: Promise<unknown> = Promise.resolve();
  let left = false;
  usePageLeave(`editor:${sourceId}`, () => {
    left = true;
  });

  /** 去掉这次改动；期间又改过的项留给后一次，值相同也算。 */
  const drop = (patch: SourcePatch) =>
    edits.update((all) => Object.fromEntries(Object.entries(all).filter(([key]) => owners.get(key) !== patch)));
  const reject = (patch: SourcePatch, source: RssSourceDto, reason: string, lost = false) => {
    batch(() => {
      drop(patch);
      errors.update((all) => ({ ...all, ...Object.fromEntries(Object.keys(patch).map((key) => [key, reason])) }));
    });
    if (!left) return;
    const items = new Set((Object.keys(patch) as SourceKey[]).map((key) => translate(LABELS[key])));
    toast.show({ tone: "error", text: t(lost ? "appRssUnconfirmed" : "appRssUnsaved", { name: sourceDisplayName(source), item: [...items].join(" · "), reason }) });
  };

  const send = async (patch: SourcePatch): Promise<boolean> => {
    const source = untracked(stored);
    if (source === undefined) {
      drop(patch);
      return false;
    }
    const built = buildSourceInput(untracked(read), source, null);
    if (!built.ok) {
      reject(patch, source, translate(built.key));
      return false;
    }
    try {
      await host.rpc.daemon.rss.updateSource({ ...built.input, sourceId });
    } catch (error) {
      reject(patch, source, hostFailure(error, host), lostRequestText(error, host.name()) !== null);
      return false;
    }
    setTimeout(() => drop(patch), CONFIRM_MS);
    return true;
  };

  return {
    source: stored,
    form: computed(read),
    error: (key) => errors()[key] ?? null,
    save(change) {
      const patch = { ...change };
      for (const key of Object.keys(patch)) owners.set(key, patch);
      batch(() => {
        edits.update((all) => ({ ...all, ...patch }));
        errors.update((all) => Object.fromEntries(Object.entries(all).filter(([key]) => !(key in patch))));
      });
      const result = tail.then(() => send(patch));
      tail = result;
      return result;
    },
  };
}
