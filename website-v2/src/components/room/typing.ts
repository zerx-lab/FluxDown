/**
 * 终端输入框的事件归类:文字只认 input 事件,keydown 只管回车、退格与翻历史。
 * 两边都收会把输入法的字母打两遍 —— 组字的第一下按键 `isComposing` 仍是 false。
 */

/** 被输入法接管的按键;Safari 用回车确认选字时 `isComposing` 已是 false,也只能靠它认 */
const IME_KEY = 229;
const EDIT_KEYS: ReadonlySet<string> = new Set(["Enter", "Backspace", "ArrowUp", "ArrowDown"]);

export interface TypingSink {
  /** 编辑键;返回是否已处理 */
  type(key: string): boolean;
  /** 正在拼、还没上屏的内容 */
  compose(text: string): void;
  /** 上屏的文字 */
  insert(text: string): void;
}

export type KeyPress = Pick<KeyboardEvent, "key" | "keyCode" | "isComposing" | "metaKey" | "ctrlKey" | "altKey">;

/** 这一下按键归输入法,界面不该响应。 */
export const isImeKey = (event: Pick<KeyboardEvent, "keyCode" | "isComposing">): boolean => event.isComposing || event.keyCode === IME_KEY;

/** 返回 true 时调用方应阻止默认行为。 */
export function pressKey(sink: TypingSink, event: KeyPress): boolean {
  if (isImeKey(event) || event.metaKey || event.ctrlKey || event.altKey) return false;
  return EDIT_KEYS.has(event.key) && sink.type(event.key);
}

/** 把输入框里的字搬进终端并清空;重复调用无害,各浏览器 input 与 compositionend 的先后不一。 */
export function commitText(sink: TypingSink, field: { value: string }): void {
  const { value } = field;
  field.value = "";
  sink.insert(value);
}

export function inputText(sink: TypingSink, field: { value: string }, composing: boolean): void {
  if (composing) sink.compose(field.value);
  else commitText(sink, field);
}

/** 正在别的文本框里打字:不抢它的焦点。 */
function isTextField(element: Element | null): boolean {
  if (element instanceof HTMLInputElement) return element.type !== "range" && element.type !== "button";
  return element instanceof HTMLTextAreaElement || (element instanceof HTMLElement && element.isContentEditable);
}

/**
 * 坐在座位上期间让键盘一直通向终端:点画面不丢焦点,切回窗口自动接上,
 * 焦点落在按钮上时一敲字就转回来(回车、空格、Tab 仍归按钮)。`signal` 中止即放手。
 */
export function holdKeyboard(field: HTMLInputElement, canvas: HTMLElement, signal: AbortSignal): void {
  const take = () => field.focus({ preventScroll: true });
  take();
  // 默认行为会把焦点交给画布
  canvas.addEventListener(
    "mousedown",
    (event) => {
      event.preventDefault();
      take();
    },
    { signal },
  );
  window.addEventListener(
    "focus",
    () => {
      if (!isTextField(document.activeElement)) take();
    },
    { signal },
  );
  // 捕获阶段先换焦点,这一下按键的字就会落进输入框
  window.addEventListener(
    "keydown",
    (event) => {
      if (event.metaKey || event.ctrlKey || event.altKey || document.activeElement === field || isTextField(document.activeElement)) return;
      if (isImeKey(event) || (event.key.length === 1 && event.key !== " ")) take();
    },
    { signal, capture: true },
  );
}
