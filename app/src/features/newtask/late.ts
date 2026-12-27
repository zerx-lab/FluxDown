// 提交的面板已经关掉之后才有的逐条结果。同一个链接可能还在后来打开的面板或草稿里：
// 成功的从那里去掉并说明，失败的留下并写明原因，免得用户再提交一次。
import { type Accessor, batch, cleanup, effect, signal, untracked } from "nsh";
import { t } from "../../i18n";
import { recordLate } from "./draft";
import type { NewTaskForm } from "./form";
import { withoutPasswords } from "./options/model";
import { missedText, namesOf } from "./outcome";
import { shownName } from "./results/text";

/** 一批链接在一个去处的结果。只有普通值，会随草稿落盘。 */
export interface LinkResult {
  /** 写法同 `FormSeed.destination`，同一台设备的几种写法都在。 */
  readonly targets: readonly string[];
  /** 发给设备时是它的 `value`；主机为 null。 */
  readonly device: string | null;
  /** 去处的名称。 */
  readonly place: string;
  readonly added: readonly string[];
  readonly missed: readonly { readonly url: string; readonly reason: string }[];
  /** 发给设备后没有回音的；`link` 是放回输入框的写法。 */
  readonly uncertain: readonly { readonly url: string; readonly link: string }[];
}

/** 返回已经在面板上说明了的链接。 */
type Listener = (result: LinkResult, origin: object) => readonly string[];

const listeners = new Set<Listener>();

/** `origin` 是那次提交的 `BatchOrigin`，提交它的面板自己会处理。返回已经有面板说明了的链接，不用再弹提示。 */
export function publish(result: LinkResult, origin: object): ReadonlySet<string> {
  recordLate(result);
  return new Set([...listeners].flatMap((listener) => listener(result, origin)));
}

export interface LateResults {
  /** 去处换过、还用不上的结果；换回来时再处理，也要随草稿留着。 */
  pending: Accessor<readonly LinkResult[]>;
  /** 已经从表单里去掉的，写明去了哪里。 */
  notes: Accessor<readonly string[]>;
  dismiss(): void;
  /** 面板关掉之后不再接收。 */
  stop(): void;
}

export interface LateOptions {
  /** 草稿或暂存的表单里带着的结果。 */
  given: readonly LinkResult[];
  isOwn: (origin: object) => boolean;
  /** 表单刚按结果改过。 */
  onApplied: () => void;
}

/** 组件体内调用。只动结果里的那几条链接，用户改过的其他内容不变。 */
export function useLateResults(form: NewTaskForm, { given, isOwn, onApplied }: LateOptions): LateResults {
  const pending = signal<readonly LinkResult[]>(untracked(() => given.flatMap((result) => narrow(form, result) ?? [])));
  const notes = signal<readonly string[]>([]);

  const listener: Listener = (result, origin) =>
    untracked(() => {
      if (isOwn(origin)) return [];
      const mine = narrow(form, result);
      if (mine === null) return [];
      pending.update((all) => [...all, mine]);
      if (form.busy() || !isTarget(form, mine)) return [];
      const find = finder(form);
      return [...result.added, ...result.missed.map(({ url }) => url), ...result.uncertain.map(({ url }) => url)].filter(
        (url) => find(url) !== undefined,
      );
    });
  listeners.add(listener);
  const stop = () => void listeners.delete(listener);
  cleanup(stop);

  effect(() => {
    // 正在提交时表单不能动，等它结束。
    if (form.busy()) return;
    // 设备逐台记着哪些已经送到，现在选的是不是它都要记下。
    const due = pending().filter((result) => result.device !== null || isTarget(form, result));
    if (due.length === 0) return;
    untracked(() =>
      batch(() => {
        pending.update((all) => all.filter((result) => !due.includes(result)));
        for (const result of due) {
          const note = apply(form, result);
          if (note !== null) notes.update((all) => [...all, note]);
        }
        onApplied();
      }),
    );
  });
  return { pending, notes, dismiss: () => notes.set([]), stop };
}

/** 草稿不存登录信息，恢复出来的网址里没有它；用户重新填过登录信息的算另一个链接。 */
function finder(form: NewTaskForm): (url: string) => string | undefined {
  const urls = new Set(form.links().map((link) => link.url));
  return (url) => {
    if (urls.has(url)) return url;
    const plain = withoutPasswords(url);
    return urls.has(plain) ? plain : undefined;
  };
}

/** 只留表单里有的链接，网址换成表单里的写法；一条也没有时为 null。 */
function narrow(form: NewTaskForm, result: LinkResult): LinkResult | null {
  const find = finder(form);
  const keep = <T extends { readonly url: string }>(items: readonly T[]): T[] =>
    items.flatMap((item) => {
      const url = find(item.url);
      return url === undefined ? [] : [{ ...item, url }];
    });
  const added = result.added.flatMap((url) => find(url) ?? []);
  const missed = keep(result.missed);
  const uncertain = keep(result.uncertain);
  return added.length + missed.length + uncertain.length === 0 ? null : { ...result, added, missed, uncertain };
}

/** 现在选中的去处；几台设备时每台一组，组里是它的全部写法。 */
function targetsOf(form: NewTaskForm): (readonly string[])[] {
  const destination = form.destination();
  if (destination.kind === "host") return [[`host:${destination.hostId}`]];
  return form.devices().flatMap(({ value, aliases }) => (destination.values.includes(value) ? [aliases] : []));
}

const isTarget = (form: NewTaskForm, { targets }: LinkResult): boolean =>
  targetsOf(form).some((aliases) => aliases.some((target) => targets.includes(target)));

/** 返回要告诉用户的话。 */
function apply(form: NewTaskForm, result: LinkResult): string | null {
  const { device, place, missed } = result;
  const here = isTarget(form, result);
  const names = new Map(form.links().map((link) => [link.url, shownName(link, null)]));
  const nameOf = (url: string) => names.get(url) ?? url;
  // 去掉链接会清掉原因，那可能是另一条的。
  const before = form.failure();
  const gone = device === null ? result.added : deliver(form, result, device, here);
  if (gone.length > 0) form.remove(gone);
  const text = here && missed.length > 0 ? missedText(missed.map(({ url, reason }) => ({ key: url, name: nameOf(url), reason })), form.links().length) : null;
  const reasons = [...new Set([before, text].filter((reason) => reason !== null))];
  form.failure.set(reasons.length === 0 ? null : reasons.join("\n"));
  const told = gone.filter((url) => result.added.includes(url));
  if (told.length === 0) return null;
  return t(device === null ? "appNewLateAdded" : "appNewLateSent", { names: namesOf(told.map(nameOf)), place });
}

/** 记下已经发给这台设备的；现在选的每台都发过的链接可以去掉，返回它们。 */
function deliver(form: NewTaskForm, { added, uncertain }: LinkResult, target: string, here: boolean): readonly string[] {
  const urls = [...added, ...uncertain.map((item) => item.url)];
  form.delivered.update((all) => [...all, ...urls.map((key) => ({ target, key }))]);
  form.uncertain.update((all) => [...all, ...uncertain.map(({ url, link }) => ({ target, key: url, link }))]);
  if (!here) return [];
  const pairs = new Set(form.delivered().map((item) => `${item.target}\n${item.key}`));
  const chosen = targetsOf(form);
  const gone = new Set(urls.filter((url) => chosen.every((aliases) => aliases.some((alias) => pairs.has(`${alias}\n${url}`)))));
  // 去掉之后又填一次，就是要再发一次；没有回音的由用户决定。
  const unanswered = new Set(form.uncertain().map((item) => item.key));
  form.delivered.update((all) => all.filter(({ key }) => !gone.has(key) || unanswered.has(key)));
  return [...gone];
}
