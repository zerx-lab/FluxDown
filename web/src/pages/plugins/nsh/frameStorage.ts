// iframe 内 `localStorage` 的替身。文档是不透明源，浏览器自己的 `localStorage` 一读就抛 SecurityError；
// 内容随启动参数读入，写入经 `write` 交给父页按插件落盘。nsh 的 `Storage` 与 gpui 兼容层的 `localStorage` 都走这里。

import { BoundedEntries } from './storageLimits'

export type StorageWrite = (key: string, value: string | null) => void

export function createFrameStorage(initial: readonly (readonly [string, string])[], write: StorageWrite): Storage {
  const entries = new BoundedEntries(initial)
  const removeItem = (key: string) => {
    const name = String(key)
    if (entries.delete(name)) write(name, null)
  }
  return {
    get length() {
      return entries.map.size
    },
    key: (index) => [...entries.map.keys()][index] ?? null,
    getItem: (key) => entries.map.get(String(key)) ?? null,
    setItem(key, value) {
      const name = String(key)
      const text = String(value)
      if (entries.map.get(name) === text) return
      entries.set(name, text)
      write(name, text)
    },
    removeItem,
    clear() {
      for (const key of [...entries.map.keys()]) removeItem(key)
    },
  }
}
