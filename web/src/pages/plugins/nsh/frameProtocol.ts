// 父页与插件 iframe 之间的消息。握手走 window.postMessage，之后只走转移过去的 MessagePort。

import type { PluginUiFileDto } from '../../../lib/rpc/protocol/plugin'
import type { PluginParams } from '../../../../../packages/plugin-ui/src/protocol'

/** iframe → 父页：脚本已就绪。 */
export const FRAME_READY = 'fluxdown:ready'
/** 父页 → iframe：启动参数 + MessagePort。 */
export const FRAME_INIT = 'fluxdown:init'

/** nsh 的按需 wasm 模块；字段含义由运行时解释，这里只改写 `url`。 */
export interface SideModule {
  url: string
  [key: string]: unknown
}

/** 所有应用共用的 `--shared-runtime` 文件。 */
export interface RuntimeFiles {
  player: string
  wasm: string
  sides: Record<string, SideModule>
  data: Record<string, string>
}

/** `nsh package` 写进页面 `#nsh-app` 的应用配置（去掉运行时部分）。 */
export interface AppConfig {
  /** 应用入口；插件自带界面（app 模式）没有，改用包内文件。 */
  code?: string
  appId: string
  capabilities: string
  linked: boolean
  nativeExports: Record<string, string[]>
  chunks: Record<string, string>
  assets: Record<string, string>
  entrySides: string[]
  fonts: string[]
  chunkFonts: Record<string, string[]>
  chunkSides: Record<string, string[]>
}

export interface FrameBoot {
  runtime: RuntimeFiles
  app: AppConfig
  /** app / gpui 模式的插件包。 */
  package?: { entry: string; files: PluginUiFileDto[] }
  params: PluginParams
  /** 该插件界面已存的 `localStorage` 内容。 */
  storage: [string, string][]
}

export type FromFrame =
  | { type: 'call'; id: number; name: string; args: unknown }
  | { type: 'post'; name: string; args: unknown }
  /** `localStorage` 写入；`value` 为 null 即删除。 */
  | { type: 'storage'; key: string; value: string | null }
  | { type: 'mounted' }
  /** 应用起不来或引擎崩溃。 */
  | { type: 'error'; message: string }

export type ToFrame =
  | { type: 'reply'; id: number; ok: true; value: unknown }
  | { type: 'reply'; id: number; ok: false; error: string }
  | { type: 'event'; name: string; data: unknown }
