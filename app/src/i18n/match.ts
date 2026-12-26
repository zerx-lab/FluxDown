// 首选语言 → 词典。规则与 crates/i18n、web/src/i18n/catalog.ts 相同，另外按首选顺序逐个尝试。

const FALLBACK = "en";
/** 用繁体的文字或地区；其余中文一律用简体。 */
const TRADITIONAL: Record<string, true> = { hant: true, tw: true, hk: true, mo: true };

const normalize = (tag: string): string => tag.trim().toLowerCase().replaceAll("_", "-");

/**
 * 每个首选语言依次尝试：完全一致 → 中文按简繁 → 同一主语言 → 同一主语言的其他地区。
 * 全部不中时用英文。返回值取自 `available`，保留原大小写。
 */
export function matchLanguage(preferred: readonly string[], available: readonly string[]): string {
  const byTag = new Map(available.map((tag) => [normalize(tag), tag]));
  for (const wanted of preferred.map(normalize)) {
    const exact = byTag.get(wanted);
    if (exact) return exact;
    const [primary = "", scriptOrRegion = ""] = wanted.split("-");
    const base = primary === "zh" && TRADITIONAL[scriptOrRegion] === true ? "zh-tw" : primary;
    const match = byTag.get(base) ?? available.find((tag) => normalize(tag).split("-")[0] === primary);
    if (match) return match;
  }
  return FALLBACK;
}
