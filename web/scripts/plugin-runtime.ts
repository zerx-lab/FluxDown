// 把 NSH 共享运行时与 `packages/plugin-ui` 的 portable / gpui 两个应用打包到 `public/plugin-ui/`（生成物）。
// 只依赖 bun 与 `nsh`（Docker 构建阶段没有 node / git / curl）；输入未变时跳过。
//
// `public/` 会整体进 `web/dist` 并嵌入 agent：这里只放未压缩文件——agent 不认 `Accept-Encoding`，
// `.br` / `.gz` 嵌进去只占体积。

import { copyFile, mkdir, rename, rm } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import type { AppConfig, RuntimeFiles, SideModule } from '../src/pages/plugins/nsh/frameProtocol.ts'
import type { ImportSides, RuntimeManifest } from '../src/pages/plugins/nsh/runtime.ts'

const web = join(import.meta.dir, '..')
const pluginUi = join(web, '..', 'packages', 'plugin-ui')
const nshSources = join(web, 'src', 'pages', 'plugins', 'nsh')
const target = join(web, 'public', 'plugin-ui')
const work = join(web, 'node_modules', '.cache', 'plugin-ui')
const APPS = ['portable', 'gpui'] as const
/** 插件脚本可能引用的模块 → nsh 生成的类型声明（值导出从这里枚举）。 */
const MODULE_TYPES: Record<string, string> = {
  nsh: 'index',
  'nsh/base': 'base',
  'nsh/base/plot': 'base/plot',
  'nsh/desktop': 'desktop',
  'nsh/mobile': 'mobile',
  'nsh/web': 'web',
  'nsh/i18n': 'i18n',
  'nsh/updater': 'updater',
}
/** 整个模块由按需 wasm 提供的标准模块。 */
const STANDARD_MODULES = ['crypto', 'url', 'zlib']

/** 打包页自带的加载脚本与样式由 `frame.ts` / `frameDocument` 取代。 */
const PAGE_ONLY = /(^|\/)(index\.html|manifest\.webmanifest|nsh-(start|prefetch|page)\.[0-9a-f]+\.(js|css))$|\.(br|gz)$/

/** 打包页 `#nsh-app` 里本脚本读取的字段；空集合会整个省略。 */
interface PackagedPage {
  id: string
  wasm: string
  runtime: string
  code: string
  capabilities: string
  linked: boolean
  rust: boolean
  nativeExports?: Record<string, string[]>
  chunks?: Record<string, string>
  assets?: Record<string, string>
  data?: Record<string, string>
  sides?: Record<string, SideModule>
  fonts?: string[]
  chunkFonts?: Record<string, string[]>
  chunkSides?: Record<string, string[]>
  entryChunks?: string[]
  entrySides?: string[]
}

const nsh = Bun.which('nsh')
if (nsh === null) {
  console.error('plugin-ui: 找不到 `nsh`。插件界面运行时由它打包，安装 0.11 版后重试。')
  process.exit(1)
}

async function files(root: string): Promise<string[]> {
  return (await Array.fromAsync(new Bun.Glob('**/*').scan({ cwd: root, onlyFiles: true }))).sort()
}

async function inputStamp(): Promise<string> {
  const hash = new Bun.CryptoHasher('sha256')
  hash.update(await Bun.$`${nsh} --version`.text())
  const inputs = [
    import.meta.path,
    ...['frame.ts', 'frameProtocol.ts', 'frameStorage.ts', 'linker.ts', 'scan.ts', 'storageLimits.ts'].map((name) => join(nshSources, name)),
    join(nshSources, '../../../lib/copy.ts'),
    // 点目录（`.nsh/` 生成物）默认不扫。
    ...(await files(pluginUi)).filter((path) => !/^(node_modules|tests)\//.test(path)).map((path) => join(pluginUi, path)),
  ]
  for (const path of inputs) {
    hash.update(path)
    hash.update(await Bun.file(path).bytes())
  }
  return hash.digest('hex')
}

async function buildPage(entry: string, out: string): Promise<{ page: PackagedPage; all: string[]; root: string }> {
  await Bun.$`${nsh} package --target web --shared-runtime -o ${out} ${entry}`
  const all = await files(out)
  const index = all.find((path) => path.endsWith('/index.html'))
  if (index === undefined) throw new Error(`plugin-ui: ${entry} 的打包产物没有 index.html`)
  const match = /<script type="application\/json" id="nsh-app">([\s\S]*?)<\/script>/.exec(await Bun.file(join(out, index)).text())
  if (!match?.[1]) throw new Error(`plugin-ui: ${entry} 的打包页缺少 #nsh-app，nsh 版本是否变了？`)
  return { page: JSON.parse(match[1]) as PackagedPage, all, root: index.slice(0, -'index.html'.length) }
}

/**
 * 哪个导出需要哪个按需 wasm 只有打包器知道：每个导出做成一个单独的动态块，读它的 `chunkSides`。
 * 插件自带界面（app 模式）靠这张表在启动前装好用到的组件。
 */
async function importSides(): Promise<ImportSides> {
  const probes: { module: string; name: string; code: string }[] = []
  for (const [module, types] of Object.entries(MODULE_TYPES)) {
    const source = await Bun.file(join(pluginUi, '.nsh', 'types', 'nsh', `${types}.d.ts`)).text()
    for (const name of new Set([...source.matchAll(/^export declare (?:const|function|class) (\w+)/gm)].map((match) => match[1] as string))) {
      probes.push({ module, name, code: `import { ${name} } from ${JSON.stringify(module)};\nexport default ${name};\n` })
    }
  }
  for (const module of STANDARD_MODULES) probes.push({ module, name: '*', code: `import * as m from "${module}";\nexport default m;\n` })

  const project = join(work, 'probe')
  await mkdir(project, { recursive: true })
  await Bun.write(join(project, 'nsh.json'), JSON.stringify({ name: 'probe', id: 'com.fluxdown.plugin-ui.probe' }))
  await Promise.all(probes.map(({ code }, i) => Bun.write(join(project, `p${i}.ts`), code)))
  const imports = probes.map((_, i) => `import("./p${i}")`).join(',')
  await Bun.write(join(project, 'App.tsx'), `import { mount, Text } from "nsh";\nvoid Promise.all([${imports}]);\nmount(() => <Text>probe</Text>);\n`)
  const { page } = await buildPage(join(project, 'App.tsx'), join(work, 'probe-out'))

  const sides: ImportSides = {}
  probes.forEach(({ module, name }, i) => {
    const needed = page.chunkSides?.[`p${i}.js`]
    if (needed) (sides[module] ??= {})[name] = needed
  })
  return sides
}

async function packageApp(app: (typeof APPS)[number], staging: string): Promise<PackagedPage> {
  const out = join(work, app)
  const { page, all, root } = await buildPage(join(pluginUi, `${app}.tsx`), out)
  if (page.rust) throw new Error(`plugin-ui: ${app} 含 Rust 组件，无法与其它应用共享运行时`)
  for (const path of all) {
    if (!path.startsWith(root) || PAGE_ONLY.test(path)) continue
    const name = path.slice(root.length)
    const source = join(out, path)
    const destination = join(staging, name)
    // 同名（带内容哈希）文件两个应用必须一致。
    if (await Bun.file(destination).exists()) {
      if (Bun.file(destination).size !== Bun.file(source).size) throw new Error(`plugin-ui: 两个应用的 ${name} 内容不同`)
      continue
    }
    await mkdir(dirname(destination), { recursive: true })
    await copyFile(source, destination)
  }
  return page
}

const relative = (path: string) => path.replace(/^\.\//, '')

function appConfig(page: PackagedPage): AppConfig {
  return {
    code: relative(page.code),
    appId: page.id,
    capabilities: page.capabilities,
    linked: page.linked,
    nativeExports: page.nativeExports ?? {},
    chunks: page.chunks ?? {},
    assets: page.assets ?? {},
    entrySides: page.entrySides ?? [],
    fonts: [...(page.fonts ?? []), ...(page.entryChunks ?? []).flatMap((id) => page.chunkFonts?.[id] ?? [])],
    chunkFonts: page.chunkFonts ?? {},
    chunkSides: page.chunkSides ?? {},
  }
}

const stamp = await inputStamp()
const manifestFile = Bun.file(join(target, 'manifest.json'))
if ((await manifestFile.exists()) && ((await manifestFile.json()) as RuntimeManifest).stamp === stamp) {
  console.log('plugin-ui: 已是最新')
  process.exit(0)
}

await rm(work, { recursive: true, force: true })
const staging = join(work, 'staging')
await mkdir(staging, { recursive: true })

const [portable, gpui] = [await packageApp('portable', staging), await packageApp('gpui', staging)]
const runtimeOf = (page: PackagedPage): RuntimeFiles => ({ player: relative(page.runtime), wasm: page.wasm, sides: page.sides ?? {}, data: page.data ?? {} })
if (JSON.stringify(runtimeOf(portable)) !== JSON.stringify(runtimeOf(gpui))) throw new Error('plugin-ui: 两个应用的共享运行时不一致')

const frame = await Bun.build({
  entrypoints: [join(nshSources, 'frame.ts')],
  outdir: staging,
  naming: 'frame.[hash].js',
  target: 'browser',
  format: 'esm',
  minify: true,
})
const frameFile = frame.outputs[0]?.path.split('/').at(-1)
if (!frame.success || frameFile === undefined) throw new AggregateError(frame.logs, 'plugin-ui: frame.ts 打包失败')

const manifest: RuntimeManifest = {
  stamp,
  frame: frameFile,
  runtime: runtimeOf(portable),
  apps: { portable: appConfig(portable), gpui: appConfig(gpui) },
  imports: await importSides(),
}
await Bun.write(join(staging, 'manifest.json'), JSON.stringify(manifest))

const sizes = await Promise.all((await files(staging)).map(async (path) => Bun.file(join(staging, path)).size))
await rm(target, { recursive: true, force: true })
await mkdir(join(web, 'public'), { recursive: true })
await rename(staging, target)
await rm(work, { recursive: true, force: true })
console.log(`plugin-ui: ${sizes.length} 个文件，${(sizes.reduce((sum, size) => sum + size, 0) / 1e6).toFixed(1)} MB → public/plugin-ui/`)
