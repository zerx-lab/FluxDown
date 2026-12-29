// 插件界面的 nsh 能力声明：只有声明过的联网主机与宿主通道。Web 与移动端共用。

/** 两端都授予的部分；移动端外壳只接受这几项（`app/CONTRACT.md` §3.13）。 */
export interface PluginGrants {
  network: { hosts: readonly string[] }
  /** `clipboard` 同时放开读取，只给有 `desktop` 权限的插件；写入一律可经 `fluxdown.copy`。 */
  clipboard: boolean
  /** 播放声音；远程声源仍受 `network` 限制。 */
  audio: boolean
  picker: boolean
  host: string[]
  openUrl: boolean
}

export function pluginGrants(networkHosts: readonly string[], clipboard: boolean, host: string[] = ['fluxdown.*']): PluginGrants {
  return { network: { hosts: networkHosts.map(urlHost) }, clipboard, audio: true, picker: true, host, openUrl: false }
}

/** manifest 的 IPv6 主机不带方括号；NSH 按 URL 里的写法（`[::1]`）比对。 */
const urlHost = (host: string): string => (host.includes(':') && !host.startsWith('[') ? `[${host}]` : host)

/** Web 端 iframe 里的完整声明。 */
export function pluginCapabilities(networkHosts: readonly string[], privileged: boolean): string {
  const grants = pluginGrants(networkHosts, privileged)
  return JSON.stringify({
    ...grants,
    network: { ...grants.network, http: networkHosts },
    process: { execute: [], exit: false, env: [] },
    fs: { read: [], write: [] },
    statusBar: false,
  })
}
