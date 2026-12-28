// gpui-shell 插件的散装 ES 模块链接器：在 iframe 里把包内文件变成 blob 模块。
// 裸说明符换成按 `Object.keys` 生成的门面模块；动态 `import()` 延后到运行时解析，不参与静态拓扑。
// blob 模块只能按依赖顺序创建，所以静态循环依赖无法支持。

interface Token {
  type: 'id' | 'str' | 'tpl' | 'num' | 'regex' | 'punct'
  value: string
  start: number
  end: number
}

export type ImportRef =
  /**
   * 静态 import / export from：`start..end` 是说明符字符串（含引号）。
   * `names` 是被导入方的绑定名（默认导入记 `default`）；整体导入与 `export *` 记 `*`。
   */
  | { kind: 'static'; start: number; end: number; specifier: string; names: string[] | '*' }
  /** 动态 import：`start..end` 是 `import(`；`specifier` 仅在参数是字符串字面量时给出。 */
  | { kind: 'dynamic'; start: number; end: number; specifier?: string }

/** 其后允许出现正则字面量的关键字。 */
const REGEX_KEYWORDS = new Set(['return', 'typeof', 'instanceof', 'in', 'of', 'new', 'delete', 'void', 'throw', 'case', 'do', 'else', 'yield', 'await', 'default'])
/** 条件括号闭合后允许出现正则：`if (x) /a/.test(s)`。 */
const CONTROL_KEYWORDS = new Set(['if', 'while', 'for', 'with'])
const WHITESPACE = /\s/
const ID_START = /[A-Za-z_$#\\\u0080-\uffff]/
const ID_PART = /[A-Za-z0-9_$\\\u0080-\uffff]/

function quotedEnd(code: string, start: number): number {
  const quote = code[start]
  let i = start + 1
  while (i < code.length && code[i] !== quote && code[i] !== '\n') i += code[i] === '\\' ? 2 : 1
  return Math.min(i + 1, code.length)
}

/** 正则字面量的结束位置；遇换行说明这个 `/` 其实是除号，返回 null。 */
function regexEnd(code: string, start: number): number | null {
  let inClass = false
  for (let i = start + 1; i < code.length; i += 1) {
    const ch = code[i]
    if (ch === '\\') i += 1
    else if (ch === '\n') return null
    else if (inClass) inClass = ch !== ']'
    else if (ch === '[') inClass = true
    else if (ch === '/') {
      let end = i + 1
      while (end < code.length && ID_PART.test(code.charAt(end))) end += 1
      return end
    }
  }
  return null
}

/** 只为找 import 用的词法切分：跳过注释，字符串 / 模板 / 正则各自成为不透明记号。 */
function tokenize(code: string): Token[] {
  const tokens: Token[] = []
  /** `true` = 这个 `{` 是模板插值 `${`。 */
  const braces: boolean[] = []
  /** 每层 `(` 是否属于条件语句。 */
  const parens: boolean[] = []
  let controlClose = false
  let i = 0

  const push = (type: Token['type'], start: number, end: number) => {
    tokens.push({ type, value: code.slice(start, end), start, end })
    i = end
  }
  const template = (start: number, from: number) => {
    let j = from
    while (j < code.length) {
      if (code[j] === '\\') j += 2
      else if (code[j] === '`') return push('tpl', start, j + 1)
      else if (code[j] === '$' && code[j + 1] === '{') {
        braces.push(true)
        return push('punct', start, j + 2)
      } else j += 1
    }
    push('tpl', start, code.length)
  }
  const regexAllowed = () => {
    const prev = tokens.at(-1)
    if (prev === undefined) return true
    if (prev.type === 'punct') {
      if (prev.value === ')') return controlClose
      return prev.value !== ']' && prev.value !== '++' && prev.value !== '--'
    }
    if (prev.type !== 'id' || !REGEX_KEYWORDS.has(prev.value)) return false
    const before = tokens.at(-2)?.value
    return before !== '.' && before !== '?.'
  }

  while (i < code.length) {
    const ch = code.charAt(i)
    const next = code.charAt(i + 1)
    if (WHITESPACE.test(ch)) i += 1
    else if (ch === '/' && next === '/') {
      const end = code.indexOf('\n', i)
      i = end === -1 ? code.length : end
    } else if (ch === '/' && next === '*') {
      const end = code.indexOf('*/', i + 2)
      i = end === -1 ? code.length : end + 2
    } else if (ch === '"' || ch === "'") push('str', i, quotedEnd(code, i))
    else if (ch === '`') template(i, i + 1)
    else if (ch === '}' && braces.at(-1) === true) {
      braces.pop()
      template(i, i + 1)
    } else if (ch === '/') {
      const end = regexAllowed() ? regexEnd(code, i) : null
      if (end === null) push('punct', i, i + 1)
      else push('regex', i, end)
    } else if ((ch >= '0' && ch <= '9') || (ch === '.' && next >= '0' && next <= '9')) {
      let end = i + 1
      while (end < code.length && /[0-9A-Za-z_.]/.test(code.charAt(end))) end += 1
      push('num', i, end)
    } else if (ID_START.test(ch)) {
      let end = i + 1
      while (end < code.length && ID_PART.test(code.charAt(end))) end += 1
      push('id', i, end)
    } else if (ch === '.' && next === '.' && code[i + 2] === '.') push('punct', i, i + 3)
    else if ((ch === '?' && next === '.' && !/[0-9]/.test(code.charAt(i + 2))) || (ch === '+' && next === '+') || (ch === '-' && next === '-')) push('punct', i, i + 2)
    else {
      if (ch === '{') braces.push(false)
      else if (ch === '}') braces.pop()
      else if (ch === '(') {
        const prev = tokens.at(-1)?.value
        parens.push(prev !== undefined && (CONTROL_KEYWORDS.has(prev) || (prev === 'await' && tokens.at(-2)?.value === 'for')))
      } else if (ch === ')') controlClose = parens.pop() ?? false
      push('punct', i, i + 1)
    }
  }
  return tokens
}

/** 与 `tokens[open]` 配对的闭合记号下标；找不到返回 -1。 */
function matching(tokens: readonly Token[], open: number, left: string, right: string): number {
  let depth = 0
  for (let i = open; i < tokens.length; i += 1) {
    const value = tokens[i]?.value
    if (value === left) depth += 1
    else if (value === right) {
      depth -= 1
      if (depth === 0) return i
    }
  }
  return -1
}

const literal = (token: Token) => token.value.slice(1, -1).replace(/\\(.)/g, '$1')

/** `import` / `export` 与 `from` 之间的子句导入了哪些名字。 */
function clauseNames(clause: readonly Token[]): string[] | '*' {
  const names: string[] = []
  let inBraces = false
  /** 花括号里每一项只取第一个记号（`a as b` 导入的是 `a`）。 */
  let atItem = false
  for (const token of clause) {
    if (token.value === '{') inBraces = atItem = true
    else if (token.value === '}') inBraces = atItem = false
    else if (token.value === ',') atItem = inBraces
    else if (inBraces) {
      if (atItem) names.push(token.type === 'str' ? literal(token) : token.value)
      atItem = false
    } else if (token.value === '*') return '*'
    else if (token.type === 'id') names.push('default')
  }
  return names
}

function staticRef(token: Token, clause: readonly Token[]): ImportRef {
  return { kind: 'static', start: token.start, end: token.end, specifier: literal(token), names: clauseNames(clause) }
}

/** `from "x"` 从下标 `at` 开始时的说明符记号。 */
function fromClause(tokens: readonly Token[], at: number): Token | null {
  const specifier = tokens[at + 1]
  return tokens[at]?.value === 'from' && specifier?.type === 'str' ? specifier : null
}

/** 找出源码里全部模块引用，按出现顺序。 */
export function scanImports(code: string): ImportRef[] {
  const tokens = tokenize(code)
  const refs: ImportRef[] = []
  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i] as Token
    if (token.type !== 'id' || (token.value !== 'import' && token.value !== 'export')) continue
    const prev = tokens[i - 1]?.value
    if (prev === '.' || prev === '?.') continue
    const next = tokens[i + 1]
    if (next === undefined) continue
    if (token.value === 'export') {
      let at = -1
      if (next.value === '*') at = tokens[i + 2]?.value === 'as' ? i + 4 : i + 2
      else if (next.value === '{') {
        const close = matching(tokens, i + 1, '{', '}')
        if (close !== -1) at = close + 1
      }
      const specifier = at === -1 ? null : fromClause(tokens, at)
      if (specifier !== null) refs.push(staticRef(specifier, tokens.slice(i + 1, at)))
    } else if (next.type === 'str') refs.push(staticRef(next, []))
    else if (next.value === '(') {
      const close = matching(tokens, i + 1, '(', ')')
      // 空参数或紧跟 `{` 的是名为 import 的方法定义。
      if (close > i + 2 && tokens[close + 1]?.value !== '{') {
        const argument = tokens[i + 2] as Token
        refs.push({ kind: 'dynamic', start: token.start, end: next.end, specifier: close === i + 3 && argument.type === 'str' ? literal(argument) : undefined })
      }
    } else if (next.value !== '.' && next.value !== ':') {
      for (let j = i + 1; j < tokens.length; j += 1) {
        const specifier = fromClause(tokens, j)
        if (specifier !== null) {
          refs.push(staticRef(specifier, tokens.slice(i + 1, j)))
          break
        }
        const part = tokens[j] as Token
        if (part.value === '{') {
          j = matching(tokens, j, '{', '}')
          if (j === -1) break
        } else if (part.type !== 'id' && part.value !== ',' && part.value !== '*') break
      }
    }
  }
  return refs
}

/** 包内路径；裸说明符返回 null，越出包根或文件不存在抛错。 */
export function resolveSpecifier(base: string, specifier: string, has: (path: string) => boolean): string | null {
  if (!/^(\.{0,2}\/|\.\.?$)/.test(specifier)) return null
  const segments = specifier.startsWith('/') ? [] : base.split('/').slice(0, -1)
  for (const segment of specifier.split('/')) {
    if (segment === '' || segment === '.') continue
    if (segment !== '..') segments.push(segment)
    else if (segments.pop() === undefined) throw new Error(`模块路径越出插件包：${specifier}（来自 ${base}）`)
  }
  const path = segments.join('/')
  const found = [path, `${path}.js`, `${path}.mjs`, path === '' ? 'index.js' : `${path}/index.js`].find(has)
  if (found === undefined) throw new Error(`找不到模块 ${specifier}（来自 ${base}）`)
  return found
}

function facadeSource(specifier: string, names: readonly string[]): string {
  const exports = names.map((name, index) =>
    name === 'default' ? 'export default m.default;' : `const e${index} = m[${JSON.stringify(name)}];export { e${index} as ${JSON.stringify(name)} };`,
  )
  return `const m = globalThis.__fluxdownModule(${JSON.stringify(specifier)});\n${exports.join('\n')}`
}

export interface LinkerOptions {
  /** 包内 JS 模块：相对包根的路径 → 源码。 */
  files: ReadonlyMap<string, string>
  /** 把源码变成可 `import()` 的地址（iframe 里是 blob URL）。 */
  createURL(code: string, path: string): string
  /** 裸说明符的命名空间；不支持的模块返回 undefined。 */
  moduleNamespace(specifier: string): object | undefined
}

export interface Linker {
  /** 链接 `path` 及其静态依赖，返回入口地址。 */
  url(path: string): string
  /** 运行时的 `import(specifier)`，`base` 是发起方路径。 */
  importFrom(base: string, specifier: unknown): Promise<unknown>
}

/** 同时在 `globalThis` 上安装链接出的模块要用的两个入口。 */
export function createLinker({ files, createURL, moduleNamespace }: LinkerOptions): Linker {
  const modules = new Map<string, string>()
  const facades = new Map<string, string>()
  const linking: string[] = []

  const namespaceOf = (specifier: string): object => {
    const namespace = moduleNamespace(specifier)
    if (namespace === undefined) throw new Error(`插件引用了不支持的模块 "${specifier}"`)
    return namespace
  }
  const facade = (specifier: string): string => {
    let url = facades.get(specifier)
    if (url === undefined) {
      url = createURL(facadeSource(specifier, Object.keys(namespaceOf(specifier))), `facade:${specifier}`)
      facades.set(specifier, url)
    }
    return url
  }
  // 与 gpui-shell 一致：裸说明符先认宿主模块，再当作从包根起的路径。
  const locate = (base: string, specifier: string): string | null => {
    const inPackage = (candidate: string) => files.has(candidate)
    const target = resolveSpecifier(base, specifier, inPackage)
    if (target !== null || moduleNamespace(specifier) !== undefined) return target
    return [specifier, `${specifier}.js`].find(inPackage) ?? null
  }
  const url = (path: string): string => {
    const linked = modules.get(path)
    if (linked !== undefined) return linked
    if (linking.includes(path)) throw new Error(`不支持模块循环依赖：${[...linking.slice(linking.indexOf(path)), path].join(' → ')}`)
    const code = files.get(path)
    if (code === undefined) throw new Error(`插件包里没有模块 ${path}`)
    linking.push(path)
    try {
      // blob 地址不能作相对路径的基址；换成以包根为根的 `file:` 地址，与 gpui-shell 同形。
      let output = code.includes('import.meta') ? `import.meta.url=${JSON.stringify(`file:///${path.split('/').map(encodeURIComponent).join('/')}`)};` : ''
      let copied = 0
      for (const ref of scanImports(code)) {
        let replacement: string
        if (ref.kind === 'dynamic') replacement = `globalThis.__fluxdownImport(${JSON.stringify(path)},`
        else {
          const target = locate(path, ref.specifier)
          replacement = JSON.stringify(target === null ? facade(ref.specifier) : url(target))
        }
        output += code.slice(copied, ref.start) + replacement
        copied = ref.end
      }
      const result = createURL(output + code.slice(copied), path)
      modules.set(path, result)
      return result
    } finally {
      linking.pop()
    }
  }
  const importFrom = async (base: string, specifier: unknown): Promise<unknown> => {
    const name = String(specifier)
    const target = locate(base, name)
    // 插件代码运行时决定导入哪个模块。
    return import(/* @vite-ignore */ target === null ? facade(name) : url(target))
  }
  Object.assign(globalThis, { __fluxdownImport: importFrom, __fluxdownModule: namespaceOf })
  return { url, importFrom }
}
