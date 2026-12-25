// 没保存的内容：页面与面板登记在自己名下，离开之前统一在这里询问。
// 离开有四条路：返回或关闭、平板左栏换掉右栏、从通知等处打开别的内容、后台切换主机完成。
import type { Signal } from "nsh";
import { cleanup, effect, signal, untracked } from "nsh";
import { t } from "../i18n";
import { hosts, session } from "../store";
import { confirm } from "./confirm";
import { PageScopeContext } from "./page";
import { toast } from "./toast";

interface UnsavedItem {
  readonly dirty: () => boolean;
  readonly what: () => string;
  /** 内容属于打开时的主机，换主机就会丢掉。 */
  readonly hosted: boolean;
  /** 用户同意换主机、丢掉它。 */
  agreed: boolean;
}

/** 导航栈里的一页，或一个面板。 */
export interface Leavable {
  /** 登记在它名下的内容。 */
  readonly unsaved: Signal<readonly UnsavedItem[]>;
}

export const createUnsaved = (): Leavable["unsaved"] => signal<readonly UnsavedItem[]>([]);

const dirtyIn = (owners: readonly Leavable[]): UnsavedItem[] =>
  owners.flatMap(({ unsaved }) => unsaved().filter(({ dirty }) => dirty()));

/** 离开它会不会丢内容；响应式。 */
export const hasUnsaved = (owner: Leavable): boolean => dirtyIn([owner]).length > 0;

/**
 * 登记本页（或面板）没保存的内容，离开前统一询问。在组件体内调用；正在保存的不算，结果由保存的一方说明。
 * `what` 是正在编辑的东西，写在提示里。
 * 返回「先问再做」，只问这一项：页面里自己开的面板（没有登记的）关闭时用，iOS 上还要给出 `SheetAsks`。
 */
export function useUnsaved(dirty: () => boolean, what: () => string): (go: () => void) => void {
  const { session: own, unsaved } = PageScopeContext();
  if (unsaved === null) throw new Error("useUnsaved 只能在页面或面板里使用");
  const held = signal(false);
  effect(() => {
    // 换主机之后，`dirty` 读到的可能是另一台主机的数据：停在换之前的结论。
    if (own === null || session.current() === own) held.set(dirty());
  });
  const item: UnsavedItem = { dirty: () => held(), what, hosted: own !== null, agreed: false };
  unsaved.update((items) => [...items, item]);
  cleanup(() =>
    untracked(() => {
      // 关闭时登记已经清空；还在的是转屏或换主机后重建的页面。
      const pending = unsaved().includes(item);
      unsaved.update((items) => items.filter((other) => other !== item));
      if (pending && own !== null && session.current() !== own && held()) explainLost([item]);
    }),
  );
  const alone: Leavable = { unsaved: signal<readonly UnsavedItem[]>([item]) };
  return (go) => leaveThen(() => [alone], go);
}

/** 换了主机，内容已经丢掉。原来那台被移除时没得选，也就没问过：事后说明。 */
function explainLost(items: readonly UnsavedItem[]): void {
  const lost = items.filter(({ agreed }) => !agreed);
  if (lost.length === 0) return;
  const name = untracked(() => hosts.name(session.hostId()));
  toast.show({ tone: "error", text: t("appUnsavedLost", { what: namesOf(lost), name }) });
}

/** 换主机后关掉 `owner`：它的内容不再询问，没问过的说明丢了什么。 */
export function forfeit(owner: Leavable): void {
  explainLost(untracked(() => dirtyIn([owner])));
  owner.unsaved.set([]);
}

let lastQuestion: Promise<unknown> = Promise.resolve();

/** 一次只问一个：前一个答完，后一个可能已经不用问了。 */
function inTurn(ask: () => Promise<boolean>): Promise<boolean> {
  const answer = lastQuestion.then(ask);
  lastQuestion = answer.catch(() => undefined);
  return answer;
}

const namesOf = (items: readonly UnsavedItem[]): string =>
  untracked(() => items.map(({ what }) => what()).join(t("appListSeparator")));

async function askDiscard(items: readonly UnsavedItem[]): Promise<boolean> {
  const choice = await confirm({
    title: t("appUnsavedTitle"),
    message: t("appUnsavedMessage", { what: namesOf(items) }),
    cancel: t("mobileGeneralKeepEditing"),
    actions: [{ id: "discard", label: t("mobileDiscard"), destructive: true }],
  });
  return choice !== null;
}

/**
 * 离开 `owners`：没有没保存的内容时立即执行 `go`，否则同意放弃后才执行。
 * 等回答期间页面可能已经变了，`owners` 与 `go` 都按执行时的情况来。
 */
export function leaveThen(owners: () => readonly Leavable[], go: () => void): void {
  untracked(() => {
    if (dirtyIn(owners()).length === 0) {
      go();
      return;
    }
    void inTurn(async () => {
      const items = untracked(() => dirtyIn(owners()));
      return items.length === 0 || (await askDiscard(items));
    }).then((agreed) => {
      if (agreed) untracked(go);
    });
  });
}

/** 已经连上 `hostId`，换过去会丢掉 `owners` 里属于当前主机的内容：先问。返回是否换过去。 */
export function agreeToSwitch(hostId: string, owners: () => readonly Leavable[]): Promise<boolean> {
  return inTurn(async () => {
    const items = untracked(() => dirtyIn(owners()).filter(({ hosted }) => hosted));
    if (items.length === 0) return true;
    const { next, current } = untracked(() => ({ next: hosts.name(hostId), current: hosts.name(session.hostId()) }));
    const choice = await confirm({
      title: t("appUnsavedSwitchTitle", { name: next }),
      message: t("appUnsavedSwitchMessage", { name: next, what: namesOf(items) }),
      cancel: t("appUnsavedStay", { name: current }),
      actions: [{ id: "switch", label: t("densityHintSwitchAction"), destructive: true }],
    });
    for (const item of items) item.agreed = choice !== null;
    return choice !== null;
  });
}
