/** 主题市场岛：拉取云端主题列表 → 搜索 → 卡片网格。 */
import { useEffect, useMemo, useState } from "react";
import { Cloud } from "lucide-react";
import { markets } from "@/i18n/messages/markets";
import type { Lang } from "@/i18n/config";
import { filterThemes, themeIndexUrl, type ThemeIndex } from "./theme-data";
import { GridFill, SearchField, SkeletonGrid, StateMessage } from "./MarketUI";
import { ThemeCard } from "./ThemeCard";

export default function ThemeMarket({ lang }: { lang: Lang }) {
  const t = markets[lang];
  const [index, setIndex] = useState<ThemeIndex | null>(null);
  const [error, setError] = useState(false);
  const [query, setQuery] = useState("");

  useEffect(() => {
    fetch(themeIndexUrl())
      .then((r) => (r.ok ? r.json() : Promise.reject(new Error(String(r.status)))))
      .then((data: ThemeIndex) => setIndex(data))
      .catch(() => setError(true));
  }, []);

  const filtered = useMemo(() => filterThemes(index?.themes ?? [], query), [index, query]);
  const loading = index === null && !error;

  return (
    <div>
      <div className="section-tight flex flex-col gap-4 pb-6 sm:flex-row sm:items-center sm:justify-between">
        <SearchField
          value={query}
          onChange={setQuery}
          placeholder={t.themes.searchPlaceholder}
          label={t.common.search}
          clearLabel={t.common.clear}
        />
        {index && (
          <span className="num font-mono text-[11px] text-subtle" aria-live="polite">
            {t.common.results(filtered.length)}
          </span>
        )}
      </div>

      <p className="section-tight flex items-start gap-2 pb-6 text-[12.5px] leading-relaxed text-muted">
        <Cloud size={14} className="mt-0.5 shrink-0 text-subtle" aria-hidden />
        <span>{t.themes.cloudHint}</span>
      </p>

      <div className="border-t border-line">
        {loading && <SkeletonGrid />}
        {error && <StateMessage tone="danger" title={t.themes.loadError} hint={t.themes.loadErrorHint} />}
        {index && filtered.length === 0 && <StateMessage title={t.themes.empty} />}
        {index && filtered.length > 0 && (
          <div className="cells grid-cols-1 sm:grid-cols-2 lg:grid-cols-3">
            {filtered.map((theme, i) => (
              <ThemeCard key={theme.id} theme={theme} index={i} t={t.themes} lang={lang} />
            ))}
            <GridFill count={filtered.length} />
          </div>
        )}
      </div>
    </div>
  );
}
