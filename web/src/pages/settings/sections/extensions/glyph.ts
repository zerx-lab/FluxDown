import { Cloud, Code, Film, Folder, Image, Music, Package } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'

/** 按用途推断插件图标（标签、权限、名称与描述关键字）；推断不出用包裹图标。 */
export function pluginGlyph(name: string, description: string, tags: readonly string[], permissions: readonly string[], devMode: boolean): LucideIcon {
  if (devMode) return Code
  if (permissions.includes('archive')) return Folder
  const haystack = [name, description, ...tags].map((text) => text.toLowerCase())
  const mentions = (words: readonly string[]) => haystack.some((text) => words.some((word) => text.includes(word)))
  if (mentions(['music', '音乐', '歌曲'])) return Music
  if (mentions(['网盘', '云盘', 'cloud drive', 'netdisk'])) return Cloud
  if (mentions(['video', '视频', 'youtube', 'bilibili', '番剧'])) return Film
  if (mentions(['图片', '图集', 'image', 'gallery'])) return Image
  return Package
}
