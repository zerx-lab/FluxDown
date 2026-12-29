// `window`：浮层（对话框、抽屉、toast）、尺寸与外观、动作派发。
import { type JSX, signal, untracked, windowSize } from "nsh";
import { paintPath } from "./components/path";
import { DEFAULT_LINE_HEIGHT } from "./render/text";
import { dispatchFromRoots } from "./render/view_root";
import { pointerPosition } from "./render/window_events";
import { phase } from "./scope";
import { type HostStorage, Storage } from "./storage";
import { remSize, setRemSize } from "./style";
import { bodySize, params, theme } from "./theme";
import { invalidateAll, ViewEntity } from "./view";

export type Placement = "top" | "bottom" | "left" | "right";
export type ToastLevel = "info" | "success" | "warning" | "error";

export interface Overlay {
  id: number;
  view: ViewEntity;
}
export interface Dialog extends Overlay {
  escape_dismissable: boolean;
  backdrop_dismissable: boolean;
}
export interface Sheet extends Overlay {
  placement: Placement;
}
export interface Toast {
  id: string;
  title: string;
  description: string | undefined;
  level: ToastLevel;
  /** 点按卡片时先调用，随后移除。 */
  on_press?: () => void;
  /** 被移除（超时、点按、`remove_toast` / `clear_toasts`）时调用一次；同 id 替换不算移除。 */
  on_close?: () => void;
}

export const dialogs = signal<readonly Dialog[]>([]);
export const sheet = signal<Sheet | null>(null);
export const toasts = signal<readonly Toast[]>([]);
/** 家族组件挂到整个窗口最上层的浮层（如帧率面板），按序绘制。 */
export const windowLayers = signal<readonly (() => JSX.Element)[]>([]);

const timers = new Map<string, number>();
let nextId = 0;

const listed = (names: readonly string[]) => `${names.slice(0, -1).join(", ")} or ${names[names.length - 1]}`;

function guard(api: string): void {
  const current = phase();
  if (current === "render" || current === "layout")
    throw new TypeError(`${api} is not allowed during the \`${current}\` phase; overlays may only be opened or closed while handling an event or a task`);
}

function options(value: unknown, api: string, known: readonly string[]): Record<string, unknown> {
  if (value === undefined || value === null) return {};
  if (typeof value !== "object" || Array.isArray(value)) throw new TypeError(`${api} expects an object`);
  for (const key of Object.keys(value))
    if (!known.includes(key)) throw new TypeError(`unknown option \`${key}\` for ${api}; expected ${listed(known)}`);
  return value as Record<string, unknown>;
}

function contentView(content: unknown, api: string): ViewEntity {
  if (typeof content !== "function") throw new TypeError(`${api} expects a function that returns an element`);
  return ViewEntity.from({ render: () => (content as () => unknown)() });
}

function open_dialog(content: unknown, opts?: unknown): number {
  const api = "window.open_dialog(content, options)";
  guard(api);
  const chosen = options(opts, api, ["escape_dismissable", "backdrop_dismissable"]);
  const dialog: Dialog = {
    id: ++nextId,
    view: contentView(content, api),
    escape_dismissable: chosen.escape_dismissable !== false,
    backdrop_dismissable: chosen.backdrop_dismissable !== false,
  };
  dialogs.update((list) => [...list, dialog]);
  // 返回当前栈深（源码的根按位置而非身份寻址对话框）。
  return untracked(dialogs).length;
}

function close_dialog(): boolean {
  guard("window.close_dialog()");
  const list = untracked(dialogs);
  if (list.length === 0) return false;
  list[list.length - 1]!.view.release();
  dialogs.set(list.slice(0, -1));
  return true;
}

function close_all_dialogs(): number {
  guard("window.close_all_dialogs()");
  const list = untracked(dialogs);
  for (const dialog of list) dialog.view.release();
  dialogs.set([]);
  return list.length;
}

function open_sheet_at(placement: unknown, content: unknown, api = "window.open_sheet_at(placement, content)"): void {
  guard(api);
  if (placement !== "top" && placement !== "bottom" && placement !== "left" && placement !== "right")
    throw new TypeError(`${api} expects top, bottom, left or right; got ${JSON.stringify(placement)}`);
  const view = contentView(content, api);
  untracked(sheet)?.view.release();
  sheet.set({ id: ++nextId, view, placement });
}

function close_sheet(): boolean {
  guard("window.close_sheet()");
  const open = untracked(sheet);
  if (!open) return false;
  open.view.release();
  sheet.set(null);
  return true;
}

function remove_toast(id: unknown): boolean {
  guard("window.remove_toast(id)");
  return dropToast(String(id));
}

export function dropToast(id: string): boolean {
  clearTimeout(timers.get(id));
  timers.delete(id);
  const list = untracked(toasts);
  const removed = list.find((toast) => toast.id === id);
  if (!removed) return false;
  toasts.set(list.filter((toast) => toast !== removed));
  removed.on_close?.();
  return true;
}

/** 放入一条通知：同 id 原位替换并重新计时；`timeout` 为 null 时保留到被移除。 */
export function pushNotification(toast: Toast, timeout: number | null): void {
  const { id } = toast;
  toasts.update((list) => (list.some((t) => t.id === id) ? list.map((t) => (t.id === id ? toast : t)) : [...list, toast]));
  clearTimeout(timers.get(id));
  if (timeout !== null) timers.set(id, setTimeout(() => dropToast(id), timeout));
}

const LEVELS: readonly ToastLevel[] = ["info", "success", "warning", "error"];
const DEFAULT_TIMEOUT = 5000;

function push_toast(value: unknown): string {
  const api = "window.push_toast(options)";
  guard(api);
  if (typeof value !== "object" || value === null || Array.isArray(value))
    throw new TypeError(`${api} expects an object, such as { title: "Saved" }`);
  const chosen = options(value, api, ["title", "description", "level", "timeout", "id"]);
  if (typeof chosen.title !== "string") throw new TypeError(`${api} requires a \`title\`; it is the sentence the user reads`);
  const level = (chosen.level ?? "info") as ToastLevel;
  if (!LEVELS.includes(level)) throw new TypeError(`unknown toast level \`${String(level)}\`; expected ${listed(LEVELS)}`);
  const timeout = chosen.timeout === undefined ? DEFAULT_TIMEOUT : chosen.timeout;
  if (timeout !== null && (typeof timeout !== "number" || !Number.isFinite(timeout) || timeout < 0))
    throw new TypeError(`${api} expects \`timeout\` to be a number of milliseconds, or null to keep the toast until it is dismissed`);
  const id = chosen.id === undefined ? `toast-${++nextId}` : String(chosen.id);
  const toast: Toast = { id, title: chosen.title, description: chosen.description === undefined ? undefined : String(chosen.description), level };
  pushNotification(toast, timeout);
  return id;
}

const warned = new Set<string>();
/** 浏览器里做不到的窗口操作：不抛错，提示一次。 */
function unavailable(api: string): () => void {
  return () => {
    if (warned.has(api)) return;
    warned.add(api);
    console.warn(`gpui: window.${api}() is not available in the web view`);
  };
}

// 先于 `gpui.tsx` 替换全局名求值，取到的是宿主给的那一份。
export const localStorage = new Storage((globalThis as { localStorage?: HostStorage }).localStorage ?? null);
export const sessionStorage = new Storage(null);

export const gpuiWindow = {
  open_dialog,
  close_dialog,
  close_all_dialogs,
  has_active_dialog: () => dialogs().length > 0,
  open_sheet: (content: unknown) => open_sheet_at("right", content, "window.open_sheet(content)"),
  open_sheet_at: (placement: unknown, content: unknown) => open_sheet_at(placement, content),
  close_sheet,
  has_active_sheet: () => sheet() !== null,
  push_toast,
  remove_toast,
  clear_toasts(): number {
    guard("window.clear_toasts()");
    const list = untracked(toasts);
    for (const toast of list) dropToast(toast.id);
    return list.length;
  },
  localStorage,
  sessionStorage,
  paint_path: paintPath,
  dispatch_action(action: unknown): void {
    if (typeof action !== "string" || !action) throw new TypeError("window.dispatch_action(action) expects the action's name");
    dispatchFromRoots(action);
  },
  rem_size: remSize,
  line_height: () => Math.round(DEFAULT_LINE_HEIGHT * bodySize()),
  viewport_size: () => ({ width: windowSize().width, height: windowSize().height }),
  bounds: () => ({ x: 0, y: 0, width: windowSize().width, height: windowSize().height }),
  mouse_position: () => ({ ...pointerPosition }),
  appearance: () => theme().appearance,
  is_window_active: () => true,
  is_fullscreen: () => false,
  is_maximized: () => false,
  set_rem_size(size: unknown): void {
    if (typeof size !== "number" || !Number.isFinite(size) || size <= 0) throw new TypeError("window.set_rem_size(size) expects a positive number");
    setRemSize(size);
    invalidateAll();
  },
  refresh: () => invalidateAll(),
  focus_next: unavailable("focus_next"),
  focus_prev: unavailable("focus_prev"),
  activate_window: unavailable("activate_window"),
  minimize_window: unavailable("minimize_window"),
  zoom_window: unavailable("zoom_window"),
  start_window_move: unavailable("start_window_move"),
  toggle_fullscreen: unavailable("toggle_fullscreen"),
};
