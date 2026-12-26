// 列表型配置键的存储格式（GPUI `subscription::ListFormat`）。

export type ListFormat = 'lines' | 'comma'

/** 存储值中的非空条目（lines 按行；comma 按逗号/空白，兼容换行旧值）。 */
export function listEntries(format: ListFormat, stored: string): string[] {
  const parts = format === 'lines' ? stored.split(/[\n\r]/) : stored.split(/[,\s]+/)
  return parts.map((part) => part.trim()).filter((part) => part !== '')
}

/** 存储值 → 编辑区文本（每行一个条目）。 */
export function listToText(format: ListFormat, stored: string): string {
  return format === 'lines' ? stored : listEntries(format, stored).join('\n')
}

/** 编辑区文本 → 存储值：lines 只去首尾空白（保留 `#` 注释等自由文本）；comma 大小写不敏感去重。 */
export function listToStored(format: ListFormat, text: string): string {
  if (format === 'lines') return text.trim()
  const seen = new Set<string>()
  return listEntries(format, text)
    .filter((entry) => {
      const key = entry.toLowerCase()
      if (seen.has(key)) return false
      seen.add(key)
      return true
    })
    .join(',')
}

/** Unix 秒 → 本地时间 `YYYY-MM-DD HH:MM`。 */
export function formatUnix(secs: number): string {
  const d = new Date(secs * 1000)
  if (Number.isNaN(d.getTime())) return ''
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}
