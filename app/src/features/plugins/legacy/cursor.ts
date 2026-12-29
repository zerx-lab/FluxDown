// 解析器的底层：记号流、作用域、对名字的引用与要做的文本改写。

import { literal, tokenize, type Token } from "../../../shared/pluginScript";

/** 把 `code[start, end)` 换成 `text`。 */
export interface Edit { start: number; end: number; text: string }

export type Lexeme = Token & { nl: boolean };
export type Scope = { parent: Scope | null; names: Set<string>; fn: Scope };
export type Use = { token: Token; scope: Scope; shorthand: boolean; call: number | null };

const COMPOUND = [">>>=", "===", "!==", ">>>", "<<=", ">>=", "**=", "&&=", "||=", "??=", "=>", "==", "!=", "<=", ">=", "&&", "||", "??", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<", ">>", "**"];

/** 扫描器的标点是单个字符，这里拼回复合运算符，并记下换行（自动补分号用）。 */
function lex(code: string): Lexeme[] {
  const raw = tokenize(code);
  const out: Lexeme[] = [];
  let end = 0;
  for (let i = 0; i < raw.length; i += 1) {
    const token = raw[i]!;
    const lexeme: Lexeme = { ...token, nl: code.slice(end, token.start).includes("\n") };
    if (token.type === "punct" && token.value.length === 1) {
      const operator = COMPOUND.find((candidate) =>
        [...candidate].every((char, n) => raw[i + n]?.value === char && raw[i + n]!.start === token.start + n));
      if (operator) {
        lexeme.value = operator;
        lexeme.end = token.start + operator.length;
        i += operator.length - 1;
      }
    }
    end = lexeme.end;
    out.push(lexeme);
  }
  return out;
}

export const nameOf = (token: Token) => (token.type === "str" ? literal(token) : token.value);
export const isTemplate = (token: Token) =>
  (token.type === "tpl" || token.type === "punct") && token.value[0] === "`";

export class Cursor {
  protected pos = 0;
  protected readonly root: Scope;
  protected scope: Scope;
  protected readonly uses: Use[] = [];
  protected readonly edits: Edit[] = [];
  protected readonly tokens: Lexeme[];
  protected readonly eof: Lexeme;
  /** `(` 的下标 → 配对 `)` 的下标。 */
  protected readonly closers = new Map<number, number>();

  constructor(protected readonly code: string, private readonly path: string) {
    this.tokens = lex(code);
    this.eof = { type: "punct", value: "", start: code.length, end: code.length, nl: true };
    const open: number[] = [];
    this.tokens.forEach((token, i) => {
      if (token.value === "(") open.push(i);
      else if (token.value === ")") this.closers.set(open.pop() ?? -1, i);
    });
    const root = { parent: null, names: new Set<string>() } as unknown as Scope;
    root.fn = root;
    this.root = this.scope = root;
  }

  protected peek(offset = 0): Lexeme {
    return this.tokens[this.pos + offset] ?? this.eof;
  }
  protected is(value: string, offset = 0): boolean {
    return this.peek(offset).value === value;
  }
  /** 文件到此为止就报错：调用方的循环都在等一个还没出现的记号。 */
  protected next(): Lexeme {
    return this.tokens[this.pos++] ?? this.fail(this.eof);
  }
  protected eat(value: string): boolean {
    if (!this.is(value)) return false;
    this.pos++;
    return true;
  }
  protected fail(token: Lexeme = this.peek()): never {
    const line = this.code.slice(0, token.start).split("\n").length;
    throw new SyntaxError(`${this.path}:${line} 解析不了 "${token.value || "<文件末尾>"}"`);
  }
  protected expect(value: string): void {
    if (!this.eat(value)) this.fail();
  }
  /** 上一个记号的结束位置。 */
  protected lastEnd(): number {
    return this.tokens[this.pos - 1]!.end;
  }
  protected edit(start: number, end: number, text: string): void {
    this.edits.push({ start, end, text });
  }
  protected use(token: Token, shorthand: boolean, call: number | null): void {
    this.uses.push({ token, scope: this.scope, shorthand, call });
  }
  /** 在新作用域里解析；`fn` 时它也是 `var` 的作用域。 */
  protected enter(fn: boolean, body: () => void): void {
    const parent = this.scope;
    this.scope = { parent, names: new Set(), fn: parent.fn };
    if (fn) this.scope.fn = this.scope;
    body();
    this.scope = parent;
  }
}
