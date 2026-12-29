// 插件界面本机存储的父页一侧：按插件分开存进 IndexedDB（不占界面自己的 localStorage 配额）。
// 只在本浏览器有效，不发给 agent；跨设备的数据由插件自己存 `flux.storage`。

import { BoundedEntries } from './storageLimits'

const DB_NAME = 'fluxdown-plugin-storage'
const STORE = 'entries'

let database: Promise<IDBDatabase> | null = null

function openDatabase(): Promise<IDBDatabase> {
  database ??= new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, 1)
    // 主键 = [插件 identity, 键]。
    request.onupgradeneeded = () => request.result.createObjectStore(STORE)
    request.onsuccess = () => resolve(request.result)
    request.onerror = () => reject(request.error ?? new Error('IndexedDB open failed'))
  }).catch((error: unknown) => {
    database = null
    throw error
  })
  return database
}

function finished(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve()
    transaction.onabort = () => reject(transaction.error ?? new Error('IndexedDB transaction aborted'))
  })
}

export interface PluginStorage {
  initial: [string, string][]
  /** 来自插件代码，一律按不可信输入处理：类型不对或超限时抛错。 */
  write(key: unknown, value: unknown): Promise<void>
}

export async function openPluginStorage(identity: string): Promise<PluginStorage> {
  const db = await openDatabase()
  const initial: [string, string][] = []
  const reading = db.transaction(STORE, 'readonly')
  const cursor = reading.objectStore(STORE).openCursor(IDBKeyRange.bound([identity], [identity, []]))
  cursor.onsuccess = () => {
    const at = cursor.result
    if (!at) return
    initial.push([(at.key as [string, string])[1], at.value as string])
    at.continue()
  }
  await finished(reading)

  const entries = new BoundedEntries(initial)
  return {
    initial,
    async write(key, value) {
      if (typeof key !== 'string' || (typeof value !== 'string' && value !== null)) throw new TypeError('plugin storage: key and value must be strings')
      if (value === null) entries.delete(key)
      else entries.set(key, value)
      const writing = db.transaction(STORE, 'readwrite')
      if (value === null) writing.objectStore(STORE).delete([identity, key])
      else writing.objectStore(STORE).put(value, [identity, key])
      await finished(writing)
    },
  }
}
