// 插件界面的本机存储：iframe 内的同步替身（`frameStorage.ts`）与父页的落盘（`pluginStorage.ts`）共用的限额。

/** 与 gpui-shell 的 `localStorage` 相同（`storage.rs`）。 */
const MAX_KEYS = 4096
const MAX_VALUE_BYTES = 1024 * 1024
const MAX_TOTAL_BYTES = 8 * 1024 * 1024

const encoder = new TextEncoder()
const byteLength = (text: string) => encoder.encode(text).length

/** 按限额收写入的键值表；超限时抛错且内容不变。已有内容不受限：多个界面各自写入，合计可能超出。 */
export class BoundedEntries {
  readonly map = new Map<string, string>()
  private readonly sizes = new Map<string, number>()
  private total = 0

  constructor(entries: Iterable<readonly [string, string]> = []) {
    for (const [key, value] of entries) this.put(key, value, byteLength(key) + byteLength(value))
  }

  set(key: string, value: string): void {
    const valueBytes = byteLength(value)
    if (valueBytes > MAX_VALUE_BYTES) throw new Error(`localStorage: value of ${valueBytes} bytes is over the ${MAX_VALUE_BYTES}-byte limit`)
    if (!this.map.has(key) && this.map.size >= MAX_KEYS) throw new Error(`localStorage: over the ${MAX_KEYS}-key limit`)
    const size = byteLength(key) + valueBytes
    const previous = this.sizes.get(key) ?? 0
    const total = this.total - previous + size
    if (total > MAX_TOTAL_BYTES && size > previous) throw new Error(`localStorage: ${total} bytes is over the ${MAX_TOTAL_BYTES}-byte limit`)
    this.put(key, value, size)
  }

  private put(key: string, value: string, size: number): void {
    this.total += size - (this.sizes.get(key) ?? 0)
    this.map.set(key, value)
    this.sizes.set(key, size)
  }

  delete(key: string): boolean {
    this.total -= this.sizes.get(key) ?? 0
    this.sizes.delete(key)
    return this.map.delete(key)
  }
}
