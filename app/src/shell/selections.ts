// 引擎等用户选择的请求（画质、同名文件、文件清单）：何时弹出，划走后怎样找回。
// 请求来自当前主机的快照；答复后或在别处处理后从快照消失，面板随之关闭（见 `SelectionSheet`）。
import { cleanup, computed, effect, signal, untracked } from "nsh";
import { t } from "../i18n";
import type { SelectionRequestDto } from "../shared/protocol";
import { daemonField, session } from "../store";
import { selectionEntry } from "./registry";
import { currentSheet, leaveSheet, presentSheet, sheetShown } from "./sheets";
import { toast } from "./toast";

const NONE: readonly SelectionRequestDto[] = [];

/** 通知可能早于请求：连上之后等这么久还没有，才算已经处理完。 */
const ARRIVAL_WAIT_MS = 3000;

/** 当前主机的全部请求，按到达顺序；含这一端不能处理的种类。 */
export const pendingSelections = computed(() => daemonField("pendingSelections") ?? NONE);

const waiting = computed(() => pendingSelections().filter(({ kind }) => selectionEntry(kind.type) !== undefined));

/** 用户划走的请求，不再自动弹出。 */
const postponed = signal<ReadonlySet<string>>(new Set());

interface ExpectedSelection {
  hostId: string;
  requestId: string;
}

/** 通知指向的请求。它随快照到达之前，不自动弹出别的。 */
const expected = signal<ExpectedSelection | null>(null);

export const selections = {
  /** 等用户选择的请求，含划走的。下载页的横幅与任务行用它。 */
  waiting: (): readonly SelectionRequestDto[] => waiting(),

  /** 找回划走的请求；给出 `requestId` 时先显示这一个。 */
  resume(requestId?: string): void {
    postponed.set(new Set());
    if (requestId !== undefined) presentSelection(requestId);
  },
};

/** 等这个请求随快照到达后立即显示；null 不再等。 */
export function expectSelection(target: ExpectedSelection | null): void {
  expected.set(target);
}

/** 正显示在面板里；同类合并的面板含全部同类请求。 */
function isShowing(target: SelectionRequestDto): boolean {
  const entry = currentSheet();
  if (entry === null || entry.sheet.name !== "selection" || !entry.open()) return false;
  const { requestId } = entry.sheet;
  if (requestId === target.requestId) return true;
  const shown = pendingSelections().find((request) => request.requestId === requestId);
  return shown?.kind.type === target.kind.type && selectionEntry(target.kind.type)?.grouped === true;
}

function presentSelection(requestId: string): void {
  const onExited = () => {
    // 关闭后仍在等待，就是用户划走了：同时在等的都先放下，不接连弹出。
    const left = untracked(waiting).map((request) => request.requestId);
    if (left.includes(requestId)) postponed.update((ids) => new Set([...ids, ...left]));
  };
  // 用户点名要看的，不排在其他等待的面板后面。
  presentSheet({ name: "selection", requestId }, onExited, "next");
}

/** 没有其他面板、主机在线时，弹出最早的一个；通知指向的请求优先，并收起正打开的面板。 */
export function watchSelections(): void {
  // 断线时显示的是旧数据，不能说已经处理过：连着的时候才计时。
  effect(() => {
    const wanted = expected();
    if (wanted === null || session.hostId() !== wanted.hostId || session.phase() !== "ready") return;
    const timer = setTimeout(() => {
      expected.set(null);
      toast.show({ text: t("appSelectionGone") });
    }, ARRIVAL_WAIT_MS);
    cleanup(() => clearTimeout(timer));
  });
  effect(() => {
    const wanted = expected();
    if (wanted !== null) {
      const target = waiting().find(({ requestId }) => requestId === wanted.requestId);
      if (target === undefined) return;
      untracked(() => {
        expected.set(null);
        if (isShowing(target)) return;
        leaveSheet(currentSheet(), () => selections.resume(target.requestId));
      });
      return;
    }
    const next = waiting().find(({ requestId }) => !postponed().has(requestId));
    if (next !== undefined && !sheetShown() && !session.readonly()) {
      untracked(() => presentSelection(next.requestId));
    }
  });
}
