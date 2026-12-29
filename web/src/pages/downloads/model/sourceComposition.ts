// 来源构成计算（纯函数）。镜像 crates/downloads/src/model/source_composition.rs，两端算法必须保持一致。
// 只列有字节的来源：没用上的路径（含被加速完全覆盖的源站）不出现在图例里。

import type { TaskProtocol } from './task'

export type SourceKind = 'origin' | 'cdn' | 'proxy' | 'nic' | 'community' | 'p2p'

export interface SourceSlice {
  kind: SourceKind
  bytes: number
  /** 0..1（downloaded == 0 时整体为 empty，不会产出切片）。 */
  fraction: number
}

export interface SourceComposition {
  empty: boolean
  downloaded: number
  slices: SourceSlice[]
  /** 加速路径字节占比 0..1。 */
  acceleratedShare: number
  p2p: boolean
}

export interface SourceBytesInput {
  cdnBytes: number
  proxyBytes: number
  nicBytes: number
  peerBytes?: number
}

const clamp = (n: number): number => (Number.isFinite(n) && n > 0 ? Math.floor(n) : 0)

export function composeSources(protocol: TaskProtocol, downloadedRaw: number, bytes: SourceBytesInput | null | undefined): SourceComposition {
  const downloaded = clamp(downloadedRaw)
  if (downloaded === 0) return { empty: true, downloaded: 0, slices: [], acceleratedShare: 0, p2p: protocol === 'bt' || protocol === 'ed2k' }
  if (protocol === 'bt' || protocol === 'ed2k') {
    return { empty: false, downloaded, slices: [{ kind: 'p2p', bytes: downloaded, fraction: 1 }], acceleratedShare: 0, p2p: true }
  }
  let cdn = clamp(bytes?.cdnBytes ?? 0)
  let proxy = clamp(bytes?.proxyBytes ?? 0)
  let nic = clamp(bytes?.nicBytes ?? 0)
  let community = clamp(bytes?.peerBytes ?? 0)
  const accel = cdn + proxy + nic + community
  if (accel > downloaded) {
    cdn = Math.floor((cdn * downloaded) / accel)
    proxy = Math.floor((proxy * downloaded) / accel)
    nic = Math.floor((nic * downloaded) / accel)
    community = Math.floor((community * downloaded) / accel)
  }
  const scaledAccel = cdn + proxy + nic + community
  const origin = downloaded - scaledAccel
  const slices: SourceSlice[] = (
    [
      ['origin', origin],
      ['cdn', cdn],
      ['proxy', proxy],
      ['nic', nic],
      ['community', community],
    ] as const
  )
    .filter(([, b]) => b > 0)
    .map(([kind, b]) => ({ kind, bytes: b, fraction: b / downloaded }))
  return { empty: false, downloaded, slices, acceleratedShare: scaledAccel / downloaded, p2p: false }
}

/** 一位小数百分比；恰为 0 → "0%"，(0, 0.001) → "<0.1%"。 */
export function formatPercent(fraction: number): string {
  if (!(fraction > 0)) return '0%'
  if (fraction < 0.001) return '<0.1%'
  return `${(fraction * 100).toFixed(1)}%`
}
