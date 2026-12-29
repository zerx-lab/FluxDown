// 聚焦的原生输入框不上报它自己要用的键（`onKeyDown` 的说明），祖先的快捷键与 `on_key_down` 收不到。
// 聚焦期间经 `keymap` 的 `forFocus` 绑定补给记录链：当前上下文里链上有处理器的脚本绑定，以及链上
// 有 `on_key_down` 时的字符键、Escape、回车与方向键。没有处理器的键不绑，输入框照常处理。
import { type Accessor, cleanup, computed, effect, type KeyEvent, keymap, signal } from "nsh";
import type { Node } from "../element";
import { bindingsAt, type KeyPayload, keyPayload } from "../keymap";
import { dispatchKey } from "./events";

/** 输入框自己消费的编辑键（gpui `Input` 的绑定深于脚本的），脚本轮不到。 */
const OWNED = new Set([
  "backspace", "delete", "left", "right", "home", "end", "shift-left", "shift-right", "shift-up", "shift-down", "shift-home", "shift-end",
  ...["a", "c", "v", "x", "z", "left", "right", "up", "down", "backspace", "delete"].flatMap((key) => [`cmd-${key}`, `ctrl-${key}`]),
  "cmd-shift-z", "ctrl-shift-z", "alt-left", "alt-right", "alt-backspace", "alt-delete",
]);

/** NSH 自己会把这些键交给输入框的祖先，再绑一次就派发两遍。 */
const REPORTED = /(^|-)(tab|f\d+)$/;

const EVENT_KEYS: Record<string, string> = {
  up: "ArrowUp", down: "ArrowDown", left: "ArrowLeft", right: "ArrowRight", space: " ", enter: "Enter", escape: "Escape",
  backspace: "Backspace", delete: "Delete", home: "Home", end: "End", pageup: "PageUp", pagedown: "PageDown", insert: "Insert",
};

/** US 键盘上按住 Shift 打出的字符。 */
const SHIFTED: Record<string, string> = {
  "1": "!", "2": "@", "3": "#", "4": "$", "5": "%", "6": "^", "7": "&", "8": "*", "9": "(", "0": ")",
  "-": "_", "=": "+", "[": "{", "]": "}", "\\": "|", ";": ":", "'": "\"", ",": "<", ".": ">", "/": "?", "`": "~",
};
const UNSHIFTED = Object.fromEntries(Object.entries(SHIFTED).map(([plain, shifted]) => [shifted, plain]));

const CHARS = [..."abcdefghijklmnopqrstuvwxyz0123456789-=[]\\;',./`"];

/** 验证码框原生没有光标，也没有自己的按键绑定：这些键它放行，而 NSH 不替它交给祖先。 */
const CODE_PASSES = [
  ...["left", "right", "home", "end", "delete"].flatMap((key) => [key, `shift-${key}`]),
  ...Array.from({ length: 12 }, (_, i) => `f${i + 1}`),
];

/** `OtpInput`：按键处理里只吃数字与退格（并 `stop_propagation`），格子填满后数字也放行。 */
export interface CodeKeys {
  full(): boolean;
}

interface Stroke {
  /** NSH 的写法。 */
  keys: string;
  payload: KeyPayload;
  /** 按键归脚本：输入框不再处理。 */
  consume: boolean;
  /** 数字键（不论修饰键）。 */
  digit: boolean;
}

/** 脚本的和弦写法 -> NSH 按键与派发给脚本的载荷。NSH 没有 `fn` 修饰键。 */
function stroke(chord: string, consume: boolean): Stroke | undefined {
  const parts = chord.split("-");
  let key = chord.endsWith("-") ? "-" : parts.pop()!;
  const has = (name: string) => parts.includes(name);
  if (has("fn")) return undefined;
  const plain = UNSHIFTED[key];
  if (plain !== undefined) key = plain;
  const shift = has("shift") || plain !== undefined;
  const code = EVENT_KEYS[key] ?? (shift ? (SHIFTED[key] ?? key.toUpperCase()) : key);
  const payload = keyPayload({
    key: code,
    modifiers: { shift, control: has("ctrl"), alt: has("alt"), platform: has("cmd"), function: false },
    repeat: false,
  } as unknown as KeyEvent);
  const name = key === "-" ? "minus" : key === "=" ? "plus" : key;
  const keys = [has("ctrl") && "ctrl", has("alt") && "alt", has("cmd") && "cmd", shift && "shift", name].filter(Boolean).join("+");
  return { keys, payload, consume, digit: /^[0-9]$/.test(key) };
}

/** `node` 处的输入框聚焦时要补绑的键。 */
function strokes(node: Node, multiline: boolean, code: boolean): Stroke[] {
  const handled = new Set<string>();
  let listens = false;
  for (let at: Node | null = node; at; at = at.parent)
    for (const name of Object.keys(at.on)) {
      if (name === "on_key_down") listens = true;
      else if (name.startsWith("on_action:")) handled.add(name.slice("on_action:".length));
    }
  const found = new Map<string, Stroke>();
  const add = (chord: string, consume: boolean) => {
    const made = !code && (OWNED.has(chord) || REPORTED.test(chord)) ? undefined : stroke(chord, consume);
    if (made && !found.has(made.keys)) found.set(made.keys, made);
  };
  if (handled.size)
    for (const binding of bindingsAt(node)) if (handled.has(binding.action)) for (const chord of binding.strokes) add(chord, true);
  if (listens) {
    // 这些键原生里既给祖先也给输入框（输入框放行或只在文本输入阶段处理）。
    for (const key of CHARS) {
      add(key, false);
      add(`shift-${key}`, false);
    }
    for (const chord of ["space", "shift-space", "escape", "cmd-enter", "ctrl-enter"]) add(chord, false);
    if (!multiline) for (const chord of ["enter", "shift-enter", "up", "down", "pageup", "pagedown"]) add(chord, false);
    if (code) for (const chord of CODE_PASSES) add(chord, false);
  }
  return [...found.values()];
}

let sequence = 0;

/** 输入框的焦点与组字处理器，在组件 setup 里调用一次。 */
export function inputKeys(node: Accessor<Node>, multiline: boolean, code?: CodeKeys) {
  const focused = signal(false);
  let composing = false;
  const plan = computed(() => (focused() ? JSON.stringify(strokes(node(), multiline, code !== undefined)) : "[]"));
  effect(() => {
    const offs = (JSON.parse(plan()) as Stroke[]).map(({ keys, payload, consume, digit }) =>
      keymap.bind(
        keys,
        () => {
          // 放行的键先到这里、后进输入框，所以按进框前的长度判断，与原生一致。
          if (!composing && (consume || !digit || code?.full() !== false)) dispatchKey(node(), payload, `input:${++sequence}`);
        },
        { forFocus: true, when: "always", repeat: true, passThrough: !consume },
      ),
    );
    cleanup(() => {
      for (const off of offs) off();
    });
  });
  return {
    onFocus: () => focused.set(true),
    onBlur: () => focused.set(false),
    onCompositionChange: (e: { composing: boolean }) => {
      composing = e.composing;
    },
  };
}
