// 表达式、绑定模式、函数与类。不建语法树，也不区分运算符优先级（与作用域无关）。

import { literal } from "../../../shared/pluginScript";
import { Cursor, isTemplate, type Scope } from "./cursor";

const words = (text: string): Record<string, true> => Object.fromEntries(text.split(" ").map((word) => [word, true]));
const BINARY = words("+ - * / % ** == != === !== < > <= >= && || ?? & | ^ << >> >>>");
const ASSIGN = words("= += -= *= /= %= **= <<= >>= >>>= &= |= ^= &&= ||= ??=");
const PREFIX = words("! ~ + - ++ --");

export abstract class ExpressionParser extends Cursor {
  /** 每个 `import()` 的说明符；运行时才知道的记 null。 */
  protected readonly dynamic: (string | null)[] = [];

  protected abstract statement(): void;

  protected functionBody(): void {
    this.expect("{");
    while (!this.eat("}")) this.statement();
  }

  /** 绑定模式；声明的名字记进 `target`，并追加到 `names`。 */
  protected pattern(target: Scope, names?: string[]): void {
    const bind = (name: string) => { target.names.add(name); names?.push(name); };
    if (this.eat("[")) {
      while (!this.eat("]")) {
        if (this.eat(",")) continue;
        this.eat("...");
        this.pattern(target, names);
        if (this.eat("=")) this.assignment();
      }
    } else if (this.eat("{")) {
      while (!this.eat("}")) {
        if (this.eat("...")) this.pattern(target, names);
        else {
          const key = this.next();
          if (key.value === "[") { this.assignment(); this.expect("]"); }
          if (this.eat(":")) this.pattern(target, names);
          else if (key.type === "id") bind(key.value);
          else this.fail(key);
          if (this.eat("=")) this.assignment();
        }
        this.eat(",");
      }
    } else {
      const token = this.next();
      if (token.type !== "id") this.fail(token);
      bind(token.value);
    }
  }

  /** 从 `var` / `let` / `const` 起，返回声明的名字。 */
  protected varDecl(noIn = false): string[] {
    const target = this.next().value === "var" ? this.scope.fn : this.scope;
    const names: string[] = [];
    do {
      this.pattern(target, names);
      if (this.eat("=")) this.assignment(noIn);
    } while (this.eat(","));
    return names;
  }

  /** 函数体比参数多一层作用域：默认值里的名字不会指到函数体内的同名变量。 */
  private bodyAfterParams(): void {
    this.enter(true, () => this.functionBody());
  }

  private params(): void {
    this.expect("(");
    while (!this.eat(")")) {
      this.eat("...");
      this.pattern(this.scope);
      if (this.eat("=")) this.assignment();
      this.eat(",");
    }
  }

  private method(): void {
    this.enter(true, () => { this.params(); this.bodyAfterParams(); });
  }

  /** 从 `function` 起；声明的名字属于当前块，表达式的名字只在函数内可见。 */
  protected func(declaration: boolean): string | null {
    this.eat("async");
    this.expect("function");
    this.eat("*");
    const name = this.is("(") ? null : this.next().value;
    if (name !== null && declaration) this.scope.names.add(name);
    this.enter(true, () => {
      if (name !== null) this.scope.names.add(name);
      this.params();
      this.bodyAfterParams();
    });
    return name;
  }

  /** `class` 之后的部分。 */
  protected classRest(declaration: boolean): string | null {
    const name = this.peek().type === "id" && !this.is("extends") ? this.next().value : null;
    if (name !== null && declaration) this.scope.names.add(name);
    this.enter(false, () => {
      if (name !== null) this.scope.names.add(name);
      if (this.eat("extends")) this.member(false);
      this.expect("{");
      while (!this.eat("}")) this.classMember();
    });
    return name;
  }

  private classMember(): void {
    if (this.eat(";")) return;
    if (this.is("static") && this.is("{", 1)) {
      this.pos++;
      this.enter(true, () => this.functionBody());
      return;
    }
    while (/^(get|set|async|static|accessor)$/.test(this.peek().value) && !/^[(=;}]$/.test(this.peek(1).value)) this.pos++;
    this.eat("*");
    if (this.next().value === "[") { this.assignment(); this.expect("]"); }
    if (this.is("(")) this.method();
    else {
      if (this.eat("=")) this.enter(true, () => this.assignment());
      this.eat(";");
    }
  }

  private property(): void {
    while (/^(get|set|async)$/.test(this.peek().value) && !/^[:(,}=]$/.test(this.peek(1).value)) this.pos++;
    this.eat("*");
    const key = this.next();
    if (key.value === "[") { this.assignment(); this.expect("]"); }
    if (this.is("(")) this.method();
    else if (this.eat(":")) this.assignment();
    else if (key.type === "id") {
      this.use(key, true, null);
      if (this.eat("=")) this.assignment();
    } else this.fail(key);
  }

  private template(): void {
    if (this.next().type === "tpl") return;
    for (;;) {
      this.expression();
      const part = this.next();
      if (part.value[0] !== "}" || part.value.length < 2) this.fail(part);
      if (part.type === "tpl") return;
    }
  }

  private args(): void {
    this.expect("(");
    while (!this.eat(")")) {
      this.eat("...");
      this.assignment();
      this.eat(",");
    }
  }

  protected primary(inNew: boolean): void {
    const token = this.next();
    if (token.type === "id") {
      switch (token.value) {
        case "function": this.pos--; this.func(false); return;
        case "async":
          if (this.is("function") && !this.peek().nl) { this.pos--; this.func(false); return; }
          break;
        case "class": this.classRest(false); return;
        case "this": case "super": case "null": case "true": case "false": return;
        case "import":
          if (this.eat(".")) this.edit(token.start, this.next().end, "__fdm.meta");
          else {
            this.edit(token.start, token.end, "__fdm.import");
            const literalOnly = this.is("(") && this.peek(1).type === "str" && (this.is(")", 2) || this.is(",", 2));
            this.dynamic.push(literalOnly ? literal(this.peek(1)) : null);
          }
          return;
      }
      this.use(token, false, !inNew && this.is("(") ? this.peek().start : null);
    } else if (isTemplate(token)) {
      this.pos--;
      this.template();
    } else if (token.type === "num" || token.type === "str" || token.type === "regex") {
      return;
    } else if (token.value === "(") {
      this.expression();
      this.expect(")");
    } else if (token.value === "[") {
      while (!this.eat("]")) {
        if (this.eat(",")) continue;
        this.eat("...");
        this.assignment();
      }
    } else if (token.value === "{") {
      while (!this.eat("}")) {
        if (this.eat("...")) this.assignment();
        else this.property();
        if (!this.eat(",") && !this.is("}")) this.fail();
      }
    } else this.fail(token);
  }

  /** 主表达式连同成员访问与调用；`inNew` 时不吃调用括号（它属于 `new`）。 */
  private member(inNew: boolean): void {
    if (this.eat("new")) {
      if (this.eat(".")) this.pos++;
      else {
        this.member(true);
        if (this.is("(")) this.args();
      }
    } else this.primary(inNew);
    for (;;) {
      if (this.eat(".")) this.pos++;
      else if (this.eat("?.")) { if (!this.is("(") && !this.is("[")) this.pos++; }
      else if (this.eat("[")) { this.expression(); this.expect("]"); }
      else if (!inNew && this.is("(")) this.args();
      else if (isTemplate(this.peek())) this.template();
      else return;
    }
  }

  private unary(): void {
    while ((this.peek().type === "punct" && PREFIX[this.peek().value]) || /^(typeof|void|delete|await)$/.test(this.peek().value)) this.pos++;
    this.member(false);
    if ((this.is("++") || this.is("--")) && !this.peek().nl) this.pos++;
  }

  private isArrow(): boolean {
    const arrowAfter = (paren: number) => (this.tokens[(this.closers.get(paren) ?? this.tokens.length) + 1] ?? this.eof).value === "=>";
    if (this.peek().type !== "id") return this.is("(") && arrowAfter(this.pos);
    if (this.is("async") && !this.peek(1).nl
      && ((this.peek(1).type === "id" && this.is("=>", 2)) || (this.is("(", 1) && arrowAfter(this.pos + 1)))) return true;
    return this.is("=>", 1);
  }

  private arrow(noIn: boolean): void {
    if (this.is("async") && !this.is("=>", 1)) this.pos++;
    this.enter(true, () => {
      if (this.is("(")) this.params();
      else this.pattern(this.scope);
      this.expect("=>");
      if (this.is("{")) this.bodyAfterParams();
      else this.assignment(noIn);
    });
  }

  protected assignment(noIn = false): void {
    if (this.isArrow()) {
      this.arrow(noIn);
      return;
    }
    if (this.eat("yield")) {
      if (!this.peek().nl && !/^[)\]},;:]?$/.test(this.peek().value)) { this.eat("*"); this.assignment(noIn); }
      return;
    }
    this.unary();
    while ((this.peek().type === "punct" && BINARY[this.peek().value]) || this.is("instanceof") || (!noIn && this.is("in"))) {
      this.pos++;
      this.unary();
    }
    if (this.eat("?")) {
      this.assignment();
      this.expect(":");
      this.assignment(noIn);
    } else if (this.peek().type === "punct" && ASSIGN[this.peek().value]) {
      this.pos++;
      this.assignment(noIn);
    }
  }

  protected expression(noIn = false): void {
    do this.assignment(noIn);
    while (this.eat(","));
  }
}
