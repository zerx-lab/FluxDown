// `cx.bind_keys` / `window.dispatch_action` / `on_action` 与按键派发。
import type { KeyEvent as NshKeyEvent } from "nsh";
import type { Node } from "./element";

/** 当前事件的传播状态（`cx.stop_propagation` / `cx.propagate`）。 */
export const propagation = { stopped: false };

export interface Modifiers {
  shift: boolean;
  control: boolean;
  alt: boolean;
  platform: boolean;
  function: boolean;
}

const KEYS: Record<string, string> = {
  ArrowUp: "up", ArrowDown: "down", ArrowLeft: "left", ArrowRight: "right", " ": "space", Enter: "enter", Escape: "escape",
  Backspace: "backspace", Delete: "delete", Tab: "tab", Home: "home", End: "end", PageUp: "pageup", PageDown: "pagedown",
  Insert: "insert", Shift: "shift", Control: "control", Alt: "alt", Meta: "platform",
};

export function modifiers(source?: Partial<Modifiers>): Modifiers {
  return {
    shift: source?.shift === true,
    control: source?.control === true,
    alt: source?.alt === true,
    platform: source?.platform === true,
    function: source?.function === true,
  };
}

/** gpui 的和弦写法，平台键恒为 `cmd`，与源码的 `script_keystroke` 一致。 */
function chord(key: string, m: Modifiers): string {
  return `${m.function ? "fn-" : ""}${m.control ? "ctrl-" : ""}${m.alt ? "alt-" : ""}${m.platform ? "cmd-" : ""}${m.shift ? "shift-" : ""}${key}`;
}

/** 脚本 `on_key_down` 收到的按键。 */
export interface KeyPayload {
  key: string;
  keystroke: string;
  key_char: string | undefined;
  modifiers: Modifiers;
  is_held: boolean;
}

export function keyPayload(e: NshKeyEvent): KeyPayload {
  const key = KEYS[e.key] ?? e.key.toLowerCase();
  const mods = modifiers(e.modifiers as Partial<Modifiers>);
  return { key, keystroke: chord(key, mods), key_char: e.key.length === 1 ? e.key : undefined, modifiers: mods, is_held: e.repeat };
}

interface Binding {
  strokes: string[];
  action: string;
  test: Predicate | undefined;
}
const bindings: Binding[] = [];
let pending: string[] = [];

const isMac = /mac|iphone|ipad/i.test((globalThis as { navigator?: { userAgent?: string } }).navigator?.userAgent ?? "");
const MODIFIER_ALIASES: Record<string, keyof Modifiers> = {
  ctrl: "control", control: "control", alt: "alt", option: "alt", cmd: "platform", super: "platform", win: "platform",
  platform: "platform", shift: "shift", fn: "function", function: "function", secondary: isMac ? "platform" : "control",
};

function parseStroke(source: string): string {
  const parts = source.toLowerCase().split("-");
  const key = source.endsWith("-") ? "-" : parts.pop()!;
  const mods = modifiers();
  for (const part of parts.filter(Boolean)) {
    const name = MODIFIER_ALIASES[part];
    if (!name) throw new TypeError(`cx.bind_keys: invalid keystroke \`${source}\``);
    mods[name] = true;
  }
  if (!key) throw new TypeError(`cx.bind_keys: invalid keystroke \`${source}\``);
  return chord(key, mods);
}

export function bindKeys(list: unknown): number {
  const shape = "cx.bind_keys(bindings) expects an array of { keystroke, action, context? }";
  if (!Array.isArray(list)) throw new TypeError(shape);
  const parsed = list.map((entry: unknown): Binding => {
    const record = entry as { keystroke?: unknown; action?: unknown; context?: unknown };
    if (typeof record?.keystroke !== "string" || typeof record.action !== "string") throw new TypeError(shape);
    return {
      strokes: record.keystroke.trim().split(/\s+/).map(parseStroke),
      action: record.action,
      test: typeof record.context === "string" ? predicate(record.context) : undefined,
    };
  });
  bindings.push(...parsed);
  return parsed.length;
}

/** 一个元素的键上下文：标识符与 `key = value`。 */
type Context = ReadonlyMap<string, string | undefined>;

/** 从根到 `node` 的键上下文栈，只含声明了 `key_context` 的元素（跨子视图）。 */
function contextsOf(node: Node): Context[] {
  const stack: Context[] = [];
  for (let at: Node | null = node; at; at = at.parent) {
    const source = at.props.key_context;
    if (typeof source !== "string") continue;
    const context = new Map<string, string | undefined>();
    for (const [, key, value] of source.matchAll(/([^\s=]+)(?:\s*=\s*([^\s=]+))?/g)) context.set(key!, value);
    stack.push(context);
  }
  return stack.reverse();
}

type Predicate = (stack: readonly Context[], all: readonly Context[]) => boolean;

/** gpui 的键上下文谓词（`keymap/context.rs`）：标识符与比较只看栈顶元素，`A > B` 要求 A 在 B 的祖先上。 */
export function predicate(source: string): Predicate {
  const tokens = source.match(/&&|\|\||==|!=|!|>|\(|\)|[^\s&|!=>()]+/g) ?? [];
  let at = 0;
  const top = (read: (context: Context) => boolean): Predicate => (stack) => stack.length > 0 && read(stack[stack.length - 1]!);
  const unary = (): Predicate => {
    const token = tokens[at++];
    if (token === "!") {
      const inner = unary();
      return (stack, all) => stack.length > 0 && !all.some((_, i) => inner(all.slice(0, i + 1), all));
    }
    if (token === "(") {
      const inner = descendant();
      at++;
      return inner;
    }
    const operator = tokens[at];
    if (operator !== "==" && operator !== "!=") return top((context) => token !== undefined && context.has(token));
    const value = tokens[at + 1];
    at += 2;
    return top((context) => (context.get(token!) === value) === (operator === "=="));
  };
  const chain = (operator: string, next: () => Predicate, join: (left: Predicate, right: Predicate) => Predicate) => (): Predicate => {
    let left = next();
    while (tokens[at] === operator) {
      at++;
      left = join(left, next());
    }
    return left;
  };
  const and = chain("&&", unary, (l, r) => (stack, all) => l(stack, all) && r(stack, all));
  const or = chain("||", and, (l, r) => (stack, all) => l(stack, all) || r(stack, all));
  const descendant = chain(">", or, (parent, child) => (stack, all) => {
    for (let i = 0; i < stack.length - 1; i++) {
      if (!parent(stack.slice(0, i + 1), all)) continue;
      const rest = stack.slice(i + 1);
      return child(rest, rest);
    }
    return false;
  });
  return descendant();
}

/** 谓词成立的最深层数；没有谓词的绑定按最深算。`null` 即不成立。 */
function depthIn(binding: Binding, stack: readonly Context[]): number | null {
  if (!binding.test) return stack.length;
  for (let depth = stack.length; depth > 0; depth--) if (binding.test(stack.slice(0, depth), stack)) return depth;
  return null;
}

/** 在 `node` 处生效的绑定，按原生优先级：上下文越深越先，同深度后绑定者先。 */
export function bindingsAt(node: Node): { strokes: readonly string[]; action: string }[] {
  const stack = contextsOf(node);
  const found: { depth: number; binding: Binding }[] = [];
  for (let i = bindings.length - 1; i >= 0; i--) {
    const depth = depthIn(bindings[i]!, stack);
    if (depth !== null) found.push({ depth, binding: bindings[i]! });
  }
  return found.sort((a, b) => b.depth - a.depth).map((entry) => entry.binding);
}

/** 按键匹配到的动作，按优先级；前一个没被处理才轮到下一个。 */
export function actionsFor(node: Node, keystroke: string): string[] {
  const strokes = [...pending, keystroke];
  const full: string[] = [];
  let partial = false;
  for (const binding of bindingsAt(node)) {
    if (!strokes.every((s, j) => binding.strokes[j] === s)) continue;
    if (binding.strokes.length === strokes.length) full.push(binding.action);
    else partial = true;
  }
  pending = full.length === 0 && partial ? strokes : [];
  return full;
}
