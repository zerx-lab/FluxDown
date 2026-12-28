// 运行时清单、iframe 文档与 CSP。只在打开插件界面时才请求 `plugin-ui/` 下的文件。

import type { AppConfig, RuntimeFiles, SideModule } from './frameProtocol'
import { scanImports } from './linker'

/** 模块 → 导出名 → 提供它的按需 wasm；键 `*` 表示引用模块即需要。 */
export type ImportSides = Record<string, Record<string, string[]>>

/** `scripts/plugin-runtime.ts` 写出的清单；路径都相对 `plugin-ui/`。 */
export interface RuntimeManifest {
  stamp: string
  frame: string
  runtime: RuntimeFiles
  apps: { portable: AppConfig; gpui: AppConfig }
  imports: ImportSides
}

/** 解析成绝对地址后的清单：iframe 的相对地址基准不是 `plugin-ui/`。 */
export interface LoadedRuntime extends RuntimeManifest {
  base: string
}

let loading: Promise<LoadedRuntime> | null = null

function absoluteValues(record: Record<string, string>, base: string): Record<string, string> {
  return Object.fromEntries(Object.entries(record).map(([key, path]) => [key, new URL(path, base).href]))
}

export function resolveManifest(manifest: RuntimeManifest, base: string): LoadedRuntime {
  const url = (path: string) => new URL(path, base).href
  const app = (config: AppConfig): AppConfig => ({
    ...config,
    code: config.code === undefined ? undefined : url(config.code),
    assets: absoluteValues(config.assets, base),
    chunks: absoluteValues(config.chunks, base),
  })
  const sides: Record<string, SideModule> = {}
  for (const [name, side] of Object.entries(manifest.runtime.sides)) sides[name] = { ...side, url: url(side.url) }
  return {
    base,
    stamp: manifest.stamp,
    frame: url(manifest.frame),
    runtime: { player: url(manifest.runtime.player), wasm: url(manifest.runtime.wasm), sides, data: absoluteValues(manifest.runtime.data, base) },
    apps: { portable: app(manifest.apps.portable), gpui: app(manifest.apps.gpui) },
    imports: manifest.imports,
  }
}

/**
 * app 模式启动前须装好的按需 wasm：组件与部分标准模块的导出在装入后才存在，
 * 而插件包没有打包期清单，只能从脚本的 import 推出。
 */
export function requiredSides(scripts: Iterable<string>, imports: ImportSides): string[] {
  const sides = new Set<string>()
  for (const code of scripts) {
    for (const ref of scanImports(code)) {
      if (ref.specifier === undefined) continue
      const module = imports[ref.specifier.replace(/^node:/, '')]
      if (module === undefined) continue
      const named = ref.kind === 'static' && ref.names !== '*' && module['*'] === undefined ? ref.names : Object.keys(module)
      for (const name of named) for (const side of module[name] ?? []) sides.add(side)
    }
  }
  return [...sides]
}

export function loadRuntime(): Promise<LoadedRuntime> {
  loading ??= (async () => {
    const base = new URL(`${import.meta.env.BASE_URL}plugin-ui/`, window.location.origin).href
    // 清单文件名固定，须每次向服务器确认；agent 对缺失路径回 index.html，故按类型判定。
    const response = await fetch(`${base}manifest.json`, { cache: 'no-cache' })
    if (!response.ok || !response.headers.get('Content-Type')?.includes('json')) {
      throw new Error(`插件界面运行时缺失（HTTP ${response.status}），请重新构建 Web 界面`)
    }
    return resolveManifest((await response.json()) as RuntimeManifest, base)
  })().catch((error: unknown) => {
    loading = null
    throw error
  })
  return loading
}

/**
 * CSP 源表达式接受的主机写法；其它内容丢弃，避免清单里的字符串改写策略。
 * CSP 语法不含 IPv6 字面量（Chrome 与 WebKit 均拒绝），所以这类主机在 Web 端连不上。
 */
const HOST_SOURCE = /^(\*\.)?[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*(:(\d{1,5}|\*))?$/

/** manifest 只写主机名，不限端口（与桌面端一致）；CSP 不写端口则只放行默认端口。 */
const anyPort = (host: string) => (/:(\d+|\*)$/.test(host) ? host : `${host}:*`)

export function frameCsp(base: string, networkHosts: readonly string[]): string {
  const hosts = networkHosts.filter((host) => HOST_SOURCE.test(host)).map(anyPort).flatMap((host) => [`https://${host}`, `http://${host}`, `wss://${host}`, `ws://${host}`])
  const list = (...sources: string[]) => [...sources, ...hosts].join(' ')
  return [
    "default-src 'none'",
    `script-src ${base} blob: 'wasm-unsafe-eval'`,
    // blob: 供运行时读取插件模块源码改写导入。
    `connect-src ${list(base, 'blob:')}`,
    `img-src ${list(base, 'blob:', 'data:')}`,
    `media-src ${list('blob:', 'data:')}`,
    `font-src ${base} blob: data:`,
    `style-src ${base} 'unsafe-inline'`,
    "base-uri 'none'",
    "form-action 'none'",
  ].join('; ')
}

/** iframe 的 `srcdoc`：不经 HTTP，所以 CSP 按视图生成，也不受 agent 的 `X-Frame-Options` 影响。 */
export function frameDocument(runtime: Pick<LoadedRuntime, 'base' | 'frame'>, networkHosts: readonly string[], dark: boolean): string {
  return [
    '<!doctype html><html><head><meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="${frameCsp(runtime.base, networkHosts)}">`,
    `<meta name="color-scheme" content="${dark ? 'dark' : 'light'}">`,
    '<style>html,body,#app{margin:0;width:100%;height:100%;overflow:hidden}</style>',
    `<script type="module" crossorigin src="${runtime.frame}"></script>`,
    '</head><body><div id="app"></div></body></html>',
  ].join('')
}

/**
 * nsh 能力声明：插件界面只有声明过的联网主机与 `fluxdown.*` 通道。
 * `clipboard` 同时放开读取，只给有 `desktop` 权限的插件；写入一律可经 `fluxdown.copy`。
 */
export function pluginCapabilities(networkHosts: readonly string[], privileged: boolean): string {
  return JSON.stringify({
    network: { hosts: networkHosts, http: networkHosts },
    process: { execute: [], exit: false, env: [] },
    fs: { read: [], write: [] },
    statusBar: false,
    clipboard: privileged,
    picker: true,
    host: ['fluxdown.*'],
    openUrl: false,
  })
}
