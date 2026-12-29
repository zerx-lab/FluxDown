// 文件大小单位后缀（纯逻辑）。当前偏好由宿主注入：Web 见 useFileSizeUnits.ts。

export type FileSizeUnits = 'legacy' | 'iec'

const LEGACY_UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'] as const
const IEC_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'] as const

let readPreference: () => FileSizeUnits = () => 'legacy'

/** 注入当前偏好的读取函数；未注入时为 `legacy`。 */
export function setFileSizeUnitsSource(read: () => FileSizeUnits): void {
  readPreference = read
}

export function getFileSizeUnits(): FileSizeUnits {
  return readPreference()
}

export function byteUnitFor(index: number, preference: FileSizeUnits): string {
  const units = preference === 'iec' ? IEC_UNITS : LEGACY_UNITS
  return units[index] ?? units[units.length - 1]
}

/** Selects the display suffix only; all byte scaling remains binary (1024). */
export function byteUnit(index: number, units = getFileSizeUnits()): string {
  return byteUnitFor(index, units)
}
