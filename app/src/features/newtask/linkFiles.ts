// 一个链接其实是一批文件：提交前先查一查，命中就让用户挑。查与挑由登记的域做（`registerLinkFiles`），这里管什么时候查、结果还算不算数。
// 没有登记时什么也不做。
import { batch, effect, signal, untracked } from "nsh";
import { isHttpUrl } from "../../shared/links";
import type { CreateTaskRequest } from "../../shared/protocol";
import { type LinkFiles, linkFiles } from "../../shell";
import type { NewTaskForm } from "./form";
import { isAwaited } from "./pending";

/**
 * 值得查的那个链接查询时用到的内容；不用查时为 null。只查单独一个、在一台主机上建、按普通请求下载的 http(s) 链接。
 * 其中任何一项变了，查到的就不再是这次要下载的东西。
 */
export function filesQuery(form: NewTaskForm): string | null {
  const destination = form.destination();
  const [link, ...rest] = form.links();
  if (form.recordFlv() || destination.kind !== "host" || link === undefined || rest.length > 0 || form.files().length > 0) return null;
  if (!isHttpUrl(link.url) || link.form !== null || link.audioUrl !== null) return null;
  // 外部唤起带来的链接已经指明了要下载什么。
  if (form.capture?.links.some(({ url }) => url === link.url)) return null;
  // 上次发出后没有回音的，先按原来的编号问清。
  if (isAwaited(destination.hostId, link.url)) return null;
  const { cookies, referrer, userAgent, headers } = form.optionsOf(link.url);
  return JSON.stringify([destination.hostId, link.url, cookies, referrer, userAgent, headers]);
}

/** `stale`：查的时候已经取消、换了链接或关了面板，结果不用。`single`：按单个文件建。`picking`：挑文件的面板开着。 */
export type Looked = "stale" | "single" | "picking";

/** 组件体内调用。 */
export function useLinkFiles(form: NewTaskForm) {
  /** 正在查的那一次；换掉它就是作废。 */
  const looking = signal<{ readonly key: string } | null>(null);
  /** 查到的；挑选面板退场之后才清掉。 */
  const found = signal<LinkFiles | null>(null);
  const open = signal(false);
  /** 上一次建组没有成功的原因。 */
  const error = signal<string | null>(null);

  effect(() => {
    if (linkFiles() === undefined) return;
    const key = filesQuery(form);
    untracked(() => {
      const current = looking();
      if (current !== null && current.key !== key) looking.set(null);
    });
  });

  return {
    found,
    open,
    error,
    /** 查询期间写在主按钮上方的话；没有在查时为 null。 */
    checking: (): string | null => (looking() === null ? null : (linkFiles()?.checking() ?? null)),
    /** 这次提交要先查什么；不用查时为 null。 */
    query: (): string | null => (linkFiles() === undefined ? null : untracked(() => filesQuery(form))),
    async look(key: string, request: CreateTaskRequest): Promise<Looked> {
      const entry = linkFiles();
      const rpc = untracked(() => form.target.rpc());
      if (entry === undefined || rpc === null) return "single";
      const current = { key };
      batch(() => {
        looking.set(current);
        form.failure.set(null);
      });
      const files = await entry.find(rpc, request);
      if (untracked(looking) !== current) return "stale";
      looking.set(null);
      if (files === null) return "single";
      batch(() => {
        error.set(null);
        found.set(files);
        open.set(true);
      });
      return "picking";
    },
    /** 不再等正在查的那一次；返回原来是否在查。 */
    cancel(): boolean {
      const was = untracked(looking) !== null;
      looking.set(null);
      return was;
    },
  };
}
