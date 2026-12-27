// 文件类型图标的数据来源：仓库内置图标包。解析与匹配规则在 `src/shared/files`，这里只负责按偏好选包。
// NSH 的 `?url` 资源必须在 `app/` 目录内，仓库图标包在外面，因此随脚本打包；没选到的包不解析。
import { signal } from "nsh";
import catppuccin from "../../../assets/icon-packs/catppuccin.json";
import lucide from "../../../assets/icon-packs/lucide.json";
import material from "../../../assets/icon-packs/material.json";
import thunder from "../../../assets/icon-packs/thunder.json";
import { defaultIcon, type FileKind, type IconPack, matchedIcon, type PackIcon, parseIconPack } from "../shared/files";

const SOURCES = new Map<string, unknown>([
  ["lucide", lucide],
  ["material", material],
  ["catppuccin", catppuccin],
  ["thunder", thunder],
]);

/** 解析过的包。 */
const parsed = new Map<string, IconPack>();

function builtin(id: string): IconPack {
  let pack = parsed.get(id);
  if (!pack) {
    const result = parseIconPack(JSON.stringify(SOURCES.get(id)));
    if (!result.ok) throw new Error(`内置图标包 ${id} 无法解析:${result.error}`);
    pack = result.pack;
    parsed.set(id, pack);
  }
  return pack;
}

const selected = signal("lucide");

/**
 * 应用偏好 `appearance.file_icon_pack`（`builtin:<id>`）。系统图标与自定义包在手机上不可用，
 * 与 Web 一样改用 Lucide。
 */
export function setFileIconPack(preference: unknown): void {
  const id = typeof preference === "string" && preference.startsWith("builtin:") ? preference.slice("builtin:".length) : "";
  selected.set(SOURCES.has(id) ? id : "lucide");
}

export interface ResolvedFileIcon {
  name: string;
  icon: PackIcon;
}

/** 选中的包先匹配，匹配不到用 Lucide，再不行用包的默认图标；响应式，换包后重新取。 */
export function resolveFileIcon(fileName: string, kind: FileKind): ResolvedFileIcon | undefined {
  const packs = (selected() === "lucide" ? ["lucide"] : [selected(), "lucide"]).map(builtin);
  const lowerName = fileName.toLowerCase();
  for (const lookup of [(pack: IconPack) => matchedIcon(pack, lowerName, kind), defaultIcon]) {
    for (const pack of packs) {
      const found = lookup(pack);
      if (found) return { name: found[0], icon: found[1] };
    }
  }
  return undefined;
}
