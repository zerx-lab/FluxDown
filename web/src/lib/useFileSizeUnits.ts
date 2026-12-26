// 文件大小单位偏好的浏览器存取与 React 绑定；导入本文件即把偏好接到 `getFileSizeUnits`（main.tsx 在启动时导入）。

import { useCallback, useSyncExternalStore } from 'react'
import { setFileSizeUnitsSource } from './fileSizeUnits'
import type { FileSizeUnits } from './fileSizeUnits'

// This is a display preference of the visiting browser, not of the download host.
// Unlike GPUI's agent-local preference, it must not affect other browsers on the same NAS.
export const FILE_SIZE_UNITS_PREF = 'appearance.file_size_units'
const CHANGE_EVENT = 'fluxdown:file-size-units-change'

let current: FileSizeUnits = 'legacy'
let initialized = false
let listeningToStorage = false

function initialize(): void {
  if (initialized) return
  initialized = true
  try {
    current = localStorage.getItem(FILE_SIZE_UNITS_PREF) === 'iec' ? 'iec' : 'legacy'
  } catch {
    // Keep the in-memory default when storage is unavailable.
  }
}

function read(): FileSizeUnits {
  initialize()
  return current
}

setFileSizeUnitsSource(read)

function onStorage(event: StorageEvent): void {
  if (event.storageArea !== localStorage || (event.key !== FILE_SIZE_UNITS_PREF && event.key !== null)) return
  const next = event.newValue === 'iec' ? 'iec' : 'legacy'
  if (next === current) return
  current = next
  initialized = true
  window.dispatchEvent(new Event(CHANGE_EVENT))
}

/** Subscribe to preference changes from this tab and, via `storage`, from other tabs. */
export function subscribeFileSizeUnits(listener: () => void): () => void {
  initialize()
  // One module-level `storage` listener for all subscribers: the DOM dedupes the shared
  // handler reference, so per-subscriber removal would detach it for everyone else.
  if (!listeningToStorage) {
    listeningToStorage = true
    window.addEventListener('storage', onStorage)
  }
  window.addEventListener(CHANGE_EVENT, listener)
  return () => window.removeEventListener(CHANGE_EVENT, listener)
}

export function setFileSizeUnits(value: FileSizeUnits): void {
  current = value
  initialized = true
  try {
    localStorage.setItem(FILE_SIZE_UNITS_PREF, value)
  } catch {
    // Keep the in-memory display preference effective when storage is unavailable.
  }
  window.dispatchEvent(new Event(CHANGE_EVENT))
}

export function useFileSizeUnits(): FileSizeUnits {
  return useSyncExternalStore(subscribeFileSizeUnits, read, () => 'legacy')
}

/** Bind a byte formatter to the preference so React can invalidate formatted output. */
export function useByteFormatter(format: (bytes: number, units: FileSizeUnits) => string): (bytes: number) => string {
  const units = useFileSizeUnits()
  return useCallback((bytes: number) => format(bytes, units), [format, units])
}
