// 插件 iframe 内的宿主脚本（`scripts/plugin-runtime.ts` 单独打包成 `plugin-ui/frame.<hash>.js`）。
// 文档是不透明源：拿不到父页的存储与凭据，唯一通道是握手收到的 MessagePort。

import { FRAME_INIT, FRAME_READY } from './frameProtocol'
import type { FrameBoot, FromFrame, SideModule, ToFrame } from './frameProtocol'
import { createFrameStorage } from './frameStorage'
import { createLinker } from './linker'
import { execCommandCopy } from '../../../lib/copy'
import type { PluginUiFileDto } from '../../../lib/rpc/protocol/plugin'
import type { ThemeSnapshot } from '../../../../../packages/plugin-ui/src/protocol'

/** 只列本脚本用到的播放器接口。 */
interface Player {
  trapped?: boolean
  views: { size: number }
  setDark(dark: boolean): void
  hostEvent(name: string, data: unknown): void
  loadSides(names: readonly string[] | undefined, sides: Record<string, SideModule>): Promise<unknown>
  runModule(url: string, options: object): Promise<void>
}

type CreatePlayer = (root: HTMLElement, options: object) => Promise<Player>

const MIME: Record<string, string> = {
  js: 'text/javascript',
  mjs: 'text/javascript',
  json: 'application/json',
  svg: 'image/svg+xml',
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  woff: 'font/woff',
  woff2: 'font/woff2',
  ttf: 'font/ttf',
  otf: 'font/otf',
}

function fileBytes({ encoding, data }: PluginUiFileDto): Uint8Array<ArrayBuffer> {
  if (encoding === 'utf8') return new TextEncoder().encode(data)
  const binary = atob(data)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i)
  return bytes
}

function blobURL(content: BlobPart, path: string): string {
  const extension = path.slice(path.lastIndexOf('.') + 1).toLowerCase()
  return URL.createObjectURL(new Blob([content], { type: MIME[extension] ?? 'application/octet-stream' }))
}

const moduleURL = (code: string, path: string) =>
  URL.createObjectURL(new Blob([`${code}\n//# sourceURL=fluxdown-plugin:/${path}`], { type: 'text/javascript' }))


async function start(boot: FrameBoot, port: MessagePort): Promise<void> {
  const send = (message: FromFrame) => port.postMessage(message)
  const fail = (error: unknown) => send({ type: 'error', message: error instanceof Error ? error.message : String(error) })
  const { app, runtime, params } = boot
  const calls = new Map<number, { resolve(value: unknown): void; reject(error: Error): void }>()
  let nextCall = 0
  let player: Player | undefined
  const early: { name: string; data: unknown }[] = []

  const deliver = (target: Player, name: string, data: unknown) => {
    if (name === 'fluxdown.theme') {
      const { dark } = data as ThemeSnapshot
      // 与父页的 color-scheme 一致时 iframe 底色透明，露出承载容器。
      document.documentElement.style.colorScheme = dark ? 'dark' : 'light'
      target.setDark(dark)
    }
    target.hostEvent(name, data)
  }
  port.onmessage = ({ data: message }: MessageEvent<ToFrame>) => {
    if (message.type === 'event') {
      if (player) deliver(player, message.name, message.data)
      else early.push(message)
      return
    }
    const call = calls.get(message.id)
    calls.delete(message.id)
    if (message.ok) call?.resolve(message.value)
    else call?.reject(new Error(message.error))
  }

  Object.defineProperty(window, 'localStorage', {
    configurable: true,
    value: createFrameStorage(boot.storage, (key, value) => send({ type: 'storage', key, value })),
  })

  try {
    // 运行时文件名带哈希，地址只有启动时才知道。
    const { createPlayer } = (await import(/* @vite-ignore */ runtime.player)) as { createPlayer: CreatePlayer }

    // 包内资源按 `asset:/` 路径取用；app 模式的资源放在入口旁的 `assets/` 下。
    const assets: Record<string, string> = { ...app.assets }
    const bytes = new Map<string, Uint8Array>()
    const scripts = new Map<string, string>()
    for (const file of boot.package?.files ?? []) {
      if (file.encoding === 'utf8' && (file.path.endsWith('.js') || file.path.endsWith('.mjs'))) {
        scripts.set(file.path, file.data)
        continue
      }
      const content = fileBytes(file)
      const key = params.mode === 'app' && file.path.startsWith('assets/') ? file.path.slice('assets/'.length) : file.path
      bytes.set(key, content)
      assets[key] = blobURL(content, file.path)
    }
    const fonts = new Map<string, Promise<void>>()
    const loadFont = (font: string): Promise<void> => {
      let load = fonts.get(font)
      if (load === undefined) {
        load = fetch(app.assets[font] ?? font).then(async (response) => {
          if (!response.ok) throw new Error(`${font}: HTTP ${response.status}`)
          bytes.set(font, new Uint8Array(await response.arrayBuffer()))
        })
        fonts.set(font, load)
      }
      return load
    }
    await Promise.all(app.fonts.map(loadFont))

    const created = await createPlayer(document.getElementById('app') as HTMLElement, {
      wasm: runtime.wasm,
      sides: runtime.sides,
      data: runtime.data,
      assets,
      dark: params.theme.dark,
      overlay: false,
      readAsset: (uri: string) => bytes.get(uri.replace(/^asset:\/+/, '')) ?? null,
      prepareChunk: (id: string) => Promise.all([...(app.chunkFonts[id] ?? []).map(loadFont), player?.loadSides(app.chunkSides[id], runtime.sides)]),
      host: {
        call: (name: string, args: unknown) =>
          new Promise((resolve, reject) => {
            nextCall += 1
            calls.set(nextCall, { resolve, reject })
            send({ type: 'call', id: nextCall, name, args })
          }),
        post: (name: string, args: unknown) => {
          // 点击手势只在本文档里有效，父页代写会被浏览器拒绝；写不了再交给父页（含失败提示）。
          const text = name === 'fluxdown.copy' ? (args as { text?: unknown } | null)?.text : undefined
          if (typeof text === 'string' && execCommandCopy(text)) return
          send({ type: 'post', name, args })
        },
      },
      // 事件回调里的错误只记日志；起不来或引擎崩溃（没有应用画面）才上报。
      onError: (message: string) => {
        if (!player || player.trapped || player.views.size <= 1) fail(message)
      },
    })
    player = created
    for (const { name, data } of early.splice(0)) deliver(created, name, data)
    await created.loadSides(app.entrySides, runtime.sides)

    let entry = app.code
    const chunks = { ...app.chunks }
    if (boot.package) {
      const { entry: path } = boot.package
      if (params.mode === 'app') {
        const code = scripts.get(path)
        if (code === undefined) throw new Error(`插件包缺少入口 ${path}`)
        entry = moduleURL(code, path)
        for (const [name, source] of scripts) if (name !== path) chunks[name] = moduleURL(source, name)
      } else {
        const linker = createLinker({
          files: scripts,
          createURL: moduleURL,
          moduleNamespace: (specifier) => {
            const scope = globalThis as { __fluxdownModules?: Record<string, object>; __nsh_browser_realm?: { modules: Map<string, object> } }
            // 与 nsh 一致：`node:x` 即 `x`。兼容层登记的覆盖版优先于运行时内置模块。
            const name = specifier.replace(/^node:/, '')
            return scope.__fluxdownModules?.[name] ?? scope.__nsh_browser_realm?.modules.get(name)
          },
        })
        // `gpui.tsx` 登记完 `__fluxdownModules` 后调用；插件模块运行时才链接出地址。
        // 包内相对路径的资源由兼容层拼在 `asset:/` 后，播放器按上面登记的 `assets` 解析。
        Object.assign(globalThis, {
          __fluxdownAssetBase: 'asset:/',
          __fluxdownLoadEntry: async () => (await import(/* @vite-ignore */ linker.url(path))) as unknown,
        })
      }
    }
    if (entry === undefined) throw new Error('插件界面缺少入口')
    await created.runModule(entry, {
      capabilities: app.capabilities,
      appId: app.appId,
      chunks,
      nativeExports: app.nativeExports,
      linked: app.linked,
      params,
    })
    send({ type: 'mounted' })
  } catch (error) {
    fail(error)
  }
}

function onInit(event: MessageEvent): void {
  const data = event.data as { type?: unknown; boot?: FrameBoot } | null
  const port = event.ports[0]
  if (event.source !== window.parent || data?.type !== FRAME_INIT || !data.boot || !port) return
  window.removeEventListener('message', onInit)
  void start(data.boot, port)
}

window.addEventListener('message', onInit)
// 父页源在沙箱里不可知；这条消息不带任何数据。
window.parent.postMessage({ type: FRAME_READY }, '*')
