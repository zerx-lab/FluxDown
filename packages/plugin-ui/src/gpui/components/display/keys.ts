// `Kbd` 的键位解析与平台写法，对应 gpui 的 `Keystroke::parse` 与 `Kbd::format`。
const MODIFIERS = ["fn", "ctrl", "alt", "shift", "cmd"] as const;
type Modifier = (typeof MODIFIERS)[number];

const agent: unknown = Reflect.get(globalThis, "navigator");
const isApple = !!agent && typeof agent === "object" && "userAgent" in agent && /mac|iphone|ipad/i.test(String(agent.userAgent));

const ALIASES: Record<string, Modifier> = {
  ctrl: "ctrl", alt: "alt", shift: "shift", fn: "fn", cmd: "cmd", super: "cmd", win: "cmd",
  secondary: isApple ? "cmd" : "ctrl",
};

const GLYPHS: Record<string, readonly [apple: string, other: string]> = {
  fn: ["fn", "Fn"], ctrl: ["⌃", "Ctrl"], alt: ["⌥", "Alt"], shift: ["⇧", "Shift"], cmd: ["⌘", "Win"],
  space: ["Space", "Space"], backspace: ["⌫", "Backspace"], delete: ["⌫", "Delete"], escape: ["⎋", "Esc"],
  enter: ["⏎", "Enter"], pagedown: ["Page Down", "Page Down"], pageup: ["Page Up", "Page Up"],
  left: ["←", "Left"], right: ["→", "Right"], up: ["↑", "Up"], down: ["↓", "Down"],
};

export function formatKeystroke(source: unknown): string {
  if (typeof source !== "string") throw new TypeError("Kbd expects one keystroke string");
  const invalid = () => new TypeError(`invalid Kbd keystroke: ${JSON.stringify(source)}`);
  const held = new Set<Modifier>();
  let key: string | undefined;
  // 以 `-` 结尾表示主键就是 `-`。
  const dash = source === "-" || source.endsWith("--");
  const parts = (dash ? source.slice(0, -1) : source).split("-");
  if (dash) parts.pop();
  for (const part of parts) {
    const modifier = ALIASES[part.toLowerCase()];
    if (modifier) held.add(modifier);
    else if (!part || key !== undefined || dash) throw invalid();
    else key = part;
  }
  if (dash) key = "-";
  if (key === undefined) {
    // 只有修饰键时，最后一个修饰键就是主键。
    const last = [...held].at(-1);
    if (!last) throw invalid();
    held.delete(last);
    key = last;
  } else if (/^[A-Z]$/.test(key)) held.add("shift");
  const glyph = (name: string) => GLYPHS[name]?.[isApple ? 0 : 1];
  const lower = key.toLowerCase();
  const shown = glyph(lower) ?? (lower.length === 1 ? lower.toUpperCase() : lower[0]!.toUpperCase() + lower.slice(1));
  return [...MODIFIERS.filter((m) => held.has(m)).map((m) => glyph(m)!), shown].join(isApple ? "" : "+");
}
