// gpui-shell 插件的散装 ES 模块链接器：在 iframe 里把包内文件变成 blob 模块。
// 裸说明符换成按 `Object.keys` 生成的门面模块；动态 `import()` 延后到运行时解析，不参与静态拓扑。
// blob 模块只能按依赖顺序创建，所以静态循环依赖无法支持。

import { cyclicModule, locateModule, missingModule, moduleURLOf, resolveSpecifier, scanImports, unsupportedModule } from './scan'

export { resolveSpecifier, scanImports }
export type { ImportRef } from './scan'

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
    if (namespace === undefined) throw new Error(unsupportedModule(specifier))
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
  const locate = (base: string, specifier: string): string | null =>
    locateModule(base, specifier, (candidate) => files.has(candidate), (name) => moduleNamespace(name) !== undefined)
  const url = (path: string): string => {
    const linked = modules.get(path)
    if (linked !== undefined) return linked
    if (linking.includes(path)) throw new Error(cyclicModule(linking, path))
    const code = files.get(path)
    if (code === undefined) throw new Error(missingModule(path))
    linking.push(path)
    try {
      // blob 地址不能作相对路径的基址；换成以包根为根的 `file:` 地址，与 gpui-shell 同形。
      let output = code.includes('import.meta') ? `import.meta.url=${JSON.stringify(moduleURLOf(path))};` : ''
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
