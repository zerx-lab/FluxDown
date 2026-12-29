import { describe, expect, test } from 'bun:test'
import { createLinker, resolveSpecifier, scanImports } from './linker'

declare const Bun: { write(path: string, data: string): Promise<number> }

const specifiers = (code: string) => scanImports(code).map((ref) => (ref.kind === 'static' ? ref.specifier : 'import()'))

/** 链接结果写成临时文件并真正 `import()`，验证改写后的语义。 */
function link(files: Record<string, string>, modules: Record<string, object> = {}) {
  const root = `/tmp/fluxdown-linker-${crypto.randomUUID()}`
  let count = 0
  const writes: Promise<unknown>[] = []
  const outputs = new Map<string, string>()
  const linker = createLinker({
    files: new Map(Object.entries(files)),
    createURL: (code, path) => {
      count += 1
      const file = `${root}/${count}.mjs`
      outputs.set(path, code)
      writes.push(Bun.write(file, code))
      return `file://${file}`
    },
    moduleNamespace: (specifier) => modules[specifier],
  })
  return {
    outputs,
    linker,
    async run(entry: string): Promise<Record<string, unknown>> {
      const url = linker.url(entry)
      await Promise.all(writes)
      return (await import(url)) as Record<string, unknown>
    },
  }
}

describe('scanImports', () => {
  test('ignores imports inside strings, templates, regex literals and comments', () => {
    const code = [
      `const a = "import x from 'no'"`,
      `const b = 'export * from "no"'`,
      'const c = `import("no") ${"import \'no\'"} export * from "no"`',
      `const d = /import\\("no"\\)/.test(a)`,
      `if (a) /import "no"/.test(a)`,
      `const e = a / 2 / 1 // import 'no'`,
      `/* export { q } from 'no' */`,
      `const f = { import: 1, export: 2 }; loader.import('no'); class G { import(name) { return name } }`,
      `export const h = 'from'`,
      `import real from "./yes.js"`,
    ].join('\n')
    expect(specifiers(code)).toEqual(['./yes.js'])
  })

  test('finds every supported import and export form', () => {
    const code = [
      `import x, { a as b, "c d" as e } from 'one'`,
      `import * as ns from "two"`,
      `import 'three'`,
      `import from from 'four'`,
      `export { f, default as g } from './five'`,
      `export * from './six'`,
      `export * as seven from './seven'`,
      'const lazy = `${import("./eight")}`',
      `const url = import.meta.url`,
    ].join('\n')
    expect(specifiers(code)).toEqual(['one', 'two', 'three', 'four', './five', './six', './seven', 'import()'])
  })
})

describe('createLinker', () => {
  test('links relative and bare modules with live semantics preserved', async () => {
    const kit = { default: 'kit-default', Button: 'kit-button', 'odd name': 7 }
    const { run } = link(
      {
        'ui/home.js': [
          `import kit, { Button as B, "odd name" as odd } from "gpui-kit"`,
          `import * as math from '../lib/math'`,
          `import def from './label.mjs'`,
          `export { twice } from '../lib/math.js'`,
          `export * from '../lib'`,
          `export * as all from "gpui-kit"`,
          `export const values = [kit, B, odd, math.twice(2), def]`,
          `export const later = () => import('../lib/' + 'math.js')`,
          `export const lazyBare = () => import("gpui-kit")`,
        ].join('\n'),
        'ui/label.mjs': `export default 'label'`,
        'lib/math.js': `export const twice = (n) => n * 2`,
        'lib/index.js': `export const fromIndex = true`,
      },
      { 'gpui-kit': kit },
    )
    const module = await run('ui/home.js')
    expect(module.values).toEqual(['kit-default', 'kit-button', 7, 4, 'label'])
    expect((module.twice as (n: number) => number)(3)).toBe(6)
    expect(module.fromIndex).toBe(true)
    expect(module.all).toMatchObject({ Button: 'kit-button' })
    const lazy = await (module.later as () => Promise<{ twice(n: number): number }>)()
    expect(lazy.twice(5)).toBe(10)
    expect(await (module.lazyBare as () => Promise<object>)()).toMatchObject({ default: 'kit-default' })
  })

  test('leaves fake imports untouched', async () => {
    const { run, outputs } = link({ 'main.js': 'export const text = `import x from "gpui-kit"`' })
    expect((await run('main.js')).text).toBe('import x from "gpui-kit"')
    expect(outputs.get('main.js')).toBe('export const text = `import x from "gpui-kit"`')
  })

  test('resolves package-root imports after host modules, like gpui-shell', async () => {
    const { run } = link(
      {
        'ui/home.js': `import { a } from 'lib/a.js'\nimport { b } from 'lib/b'\nimport { from } from 'buffer'\nexport const values = [a, b, from]\nexport const later = () => import('lib/b')`,
        'lib/a.js': `export const a = 'a'`,
        'lib/b.js': `export const b = 'b'`,
        'buffer.js': `export const from = 'package'`,
      },
      { buffer: { from: 'host' } },
    )
    const module = await run('ui/home.js')
    expect(module.values).toEqual(['a', 'b', 'host'])
    expect(await (module.later as () => Promise<object>)()).toMatchObject({ b: 'b' })
  })

  test('import.meta.url names the file inside the package', async () => {
    const { run } = link({ 'ui/my page.js': `export const data = new URL('../data.json', import.meta.url).href\nexport const self = import.meta.url` })
    expect(await run('ui/my page.js')).toMatchObject({ data: 'file:///data.json', self: 'file:///ui/my%20page.js' })
  })

  test('rejects cycles, unknown modules and paths outside the package', () => {
    const cyclic = link({ 'a.js': `import './b.js'`, 'b.js': `import './a.js'` })
    expect(() => cyclic.linker.url('a.js')).toThrow('a.js → b.js → a.js')
    expect(() => link({ 'a.js': `import fs from 'node:fs'` }).linker.url('a.js')).toThrow('node:fs')
    expect(() => resolveSpecifier('ui/a.js', '../../secret', () => true)).toThrow('越出插件包')
    expect(() => resolveSpecifier('a.js', './missing', () => false)).toThrow('找不到模块')
  })

  test('allows dynamic import back into the importer', async () => {
    const { run } = link({ 'a.js': `export const name = 'a'\nexport const load = () => import('./b.js')`, 'b.js': `export { name } from './a.js'` })
    const module = await run('a.js')
    expect(await (module.load as () => Promise<object>)()).toMatchObject({ name: 'a' })
  })
})
