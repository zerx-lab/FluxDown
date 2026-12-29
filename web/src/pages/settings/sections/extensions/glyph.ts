import { Cloud, Code, Film, Folder, Image, Music, Package } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { pluginGlyphKind } from './logic'
import type { PluginGlyphKind } from './logic'

const GLYPHS: Record<PluginGlyphKind, LucideIcon> = {
  dev: Code,
  archive: Folder,
  music: Music,
  cloud: Cloud,
  video: Film,
  image: Image,
  package: Package,
}

/** 按用途推断插件图标，规则见 `logic.ts::pluginGlyphKind`。 */
export function pluginGlyph(name: string, description: string, tags: readonly string[], permissions: readonly string[], devMode: boolean): LucideIcon {
  return GLYPHS[pluginGlyphKind(name, description, tags, permissions, devMode)]
}
