// 只为链接服务的 ES 模块解析：认出 import / export，按作用域找出对导入绑定的引用。
// 认不出的写法抛 SyntaxError，不猜。

import { literal } from "../../../shared/pluginScript";
import { nameOf, type Edit, type Scope } from "./cursor";
import { ExpressionParser } from "./expressions";

export type { Edit };

/** `name` 是被导入方的绑定名；整体导入记 `*`。 */
export interface ImportBinding { local: string; name: string }

/** 带来源模块的声明，按出现顺序（也是依赖的求值顺序）。 */
export type ModuleEntry =
  | { kind: "import"; specifier: string; bindings: ImportBinding[] }
  | { kind: "from"; specifier: string; names: [exported: string, imported: string][] }
  | { kind: "star"; specifier: string; as: string | null };

/** 对某个导入绑定的一处引用。`call` 是直接调用时 `(` 的位置。 */
export interface Reference { name: string; start: number; end: number; shorthand: boolean; call: number | null }

export interface ParsedModule {
  entries: ModuleEntry[];
  /** 本模块自己导出的绑定。 */
  exports: [exported: string, local: string][];
  references: Reference[];
  /** 去掉 `export`、包住默认导出、改写 `import()` 与 `import.meta`。 */
  edits: Edit[];
  /** 每个 `import()` 的说明符；运行时才知道的记 null。 */
  dynamic: (string | null)[];
}

class ModuleParser extends ExpressionParser {
  private readonly entries: ModuleEntry[] = [];
  private readonly exported: [string, string][] = [];

  parse(): ParsedModule {
    while (this.pos < this.tokens.length) this.statement();
    return { entries: this.entries, exports: this.exported, references: this.references(), edits: this.edits, dynamic: this.dynamic };
  }

  /** 名字是导入绑定、且没有被内层声明遮住的那些引用。 */
  private references(): Reference[] {
    const imported = new Set<string>();
    for (const entry of this.entries)
      if (entry.kind === "import") for (const binding of entry.bindings) imported.add(binding.local);
    const found: Reference[] = [];
    for (const { token, scope, shorthand, call } of this.uses) {
      if (!imported.has(token.value)) continue;
      let inner: Scope | null = scope;
      while (inner && inner !== this.root && !inner.names.has(token.value)) inner = inner.parent;
      if (inner === this.root) found.push({ name: token.value, start: token.start, end: token.end, shorthand, call });
    }
    return found;
  }

  private condition(): void {
    this.expect("(");
    this.expression();
    this.expect(")");
  }

  private block(): void {
    this.enter(false, () => this.functionBody());
  }

  private loop(): void {
    this.eat("await");
    this.expect("(");
    this.enter(false, () => {
      if (/^(var|let|const)$/.test(this.peek().value)) this.varDecl(true);
      else if (!this.is(";")) this.expression(true);
      if (this.eat("of") || this.eat("in")) this.expression();
      else {
        this.expect(";");
        if (!this.is(";")) this.expression();
        this.expect(";");
        if (!this.is(")")) this.expression();
      }
      this.expect(")");
      this.statement();
    });
  }

  private switchRest(): void {
    this.condition();
    this.expect("{");
    this.enter(false, () => {
      while (!this.eat("}")) {
        if (this.eat("case")) { this.expression(); this.expect(":"); }
        else if (this.is("default") && this.is(":", 1)) this.pos += 2;
        else this.statement();
      }
    });
  }

  private tryRest(): void {
    this.block();
    if (this.eat("catch")) this.enter(false, () => {
      if (this.eat("(")) { this.pattern(this.scope); this.expect(")"); }
      this.block();
    });
    if (this.eat("finally")) this.block();
  }

  protected statement(): void {
    const token = this.peek();
    if (token.value === "{") return this.block();
    if (this.eat(";")) return;
    switch (token.type === "id" ? token.value : "") {
      case "var": case "let": case "const": this.varDecl(); break;
      case "function": this.func(true); return;
      case "async":
        if (this.is("function", 1) && !this.peek(1).nl) { this.func(true); return; }
        this.expression();
        break;
      case "class": this.pos++; this.classRest(true); return;
      case "if":
        this.pos++;
        this.condition();
        this.statement();
        if (this.eat("else")) this.statement();
        return;
      case "for": this.pos++; this.loop(); return;
      case "while": this.pos++; this.condition(); this.statement(); return;
      case "do": this.pos++; this.statement(); this.expect("while"); this.condition(); break;
      case "switch": this.pos++; this.switchRest(); return;
      case "try": this.pos++; this.tryRest(); return;
      case "return": case "throw":
        this.pos++;
        if (!this.is(";") && !this.is("}") && !this.peek().nl) this.expression();
        break;
      case "break": case "continue":
        this.pos++;
        if (this.peek().type === "id" && !this.peek().nl) this.pos++;
        break;
      case "import":
        if (this.is("(", 1) || this.is(".", 1)) { this.expression(); break; }
        return this.importDecl();
      case "export": return this.exportDecl();
      default:
        if (token.type === "id" && this.is(":", 1)) { this.pos += 2; this.statement(); return; }
        this.expression();
    }
    this.eat(";");
  }

  /** `from` 之后的说明符，连同导入属性与分号。 */
  private source(): string {
    const token = this.next();
    if (token.type !== "str") this.fail(token);
    if ((this.is("with") || (this.is("assert") && !this.peek().nl)) && this.is("{", 1)) {
      this.pos += 2;
      while (!this.eat("}")) this.next();
    }
    this.eat(";");
    return literal(token);
  }

  private importDecl(): void {
    const start = this.next().start;
    const bindings: ImportBinding[] = [];
    if (this.peek().type !== "str") {
      if (!this.is("{") && !this.is("*")) { bindings.push({ local: this.next().value, name: "default" }); this.eat(","); }
      if (this.eat("*")) { this.expect("as"); bindings.push({ local: this.next().value, name: "*" }); }
      else if (this.eat("{")) {
        while (!this.eat("}")) {
          const name = nameOf(this.next());
          bindings.push({ local: this.eat("as") ? this.next().value : name, name });
          this.eat(",");
        }
      }
      this.expect("from");
    }
    this.entries.push({ kind: "import", specifier: this.source(), bindings });
    this.edit(start, this.lastEnd(), ";");
  }

  private exportDecl(): void {
    const start = this.next().start;
    if (this.eat("default")) return this.exportDefault(start);
    if (this.eat("*")) {
      const as = this.eat("as") ? nameOf(this.next()) : null;
      this.expect("from");
      this.entries.push({ kind: "star", specifier: this.source(), as });
    } else if (this.eat("{")) {
      const names: [string, string][] = [];
      while (!this.eat("}")) {
        const local = nameOf(this.next());
        names.push([this.eat("as") ? nameOf(this.next()) : local, local]);
        this.eat(",");
      }
      if (this.eat("from")) this.entries.push({ kind: "from", specifier: this.source(), names });
      else {
        this.eat(";");
        this.exported.push(...names);
      }
    } else {
      // 带声明的导出：去掉 `export`，声明原样保留。
      this.edit(start, this.peek().start, "");
      let names: string[];
      if (/^(var|let|const)$/.test(this.peek().value)) names = this.varDecl();
      else if (this.eat("class")) names = [this.classRest(true) ?? this.fail()];
      else names = [this.func(true) ?? this.fail()];
      this.eat(";");
      for (const name of names) this.exported.push([name, name]);
      return;
    }
    this.edit(start, this.lastEnd(), ";");
  }

  /** 有名字的函数与类保持声明（提升）；其余当表达式包起来，匿名函数和类由此得名 `default`。 */
  private exportDefault(start: number): void {
    const head = this.peek().start;
    const offset = this.is("async") && this.is("function", 1) ? 1 : 0;
    const isClass = this.is("class");
    const declaration = isClass || this.is("function", offset);
    const named = offset + 1 + (this.is("*", offset + 1) ? 1 : 0);
    if (declaration && this.peek(named).type === "id" && !this.is("extends", named)) {
      this.edit(start, head, "");
      if (isClass) this.pos++;
      const name = isClass ? this.classRest(true) : this.func(true);
      this.exported.push(["default", name!]);
      return;
    }
    this.edit(start, head, "const __fdDefault={default:");
    // 匿名声明到自己的右花括号为止，后面的括号是下一条语句。
    if (declaration) this.primary(false);
    else this.assignment();
    const end = this.lastEnd();
    this.eat(";");
    this.edit(end, end, "}.default;");
    this.exported.push(["default", "__fdDefault"]);
  }
}

export function parseModule(code: string, path: string): ParsedModule {
  return new ModuleParser(code, path).parse();
}
