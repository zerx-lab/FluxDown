/** 主题卡片：由主题 token 渲染的明 / 暗色板 + 名称 / 作者 / 版本 / 描述 / 标签 + 下载 JSON 与编辑器深链接。 */
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { Download, PencilRuler } from "lucide-react";
import type { markets } from "@/i18n/messages/markets";
import type { Lang } from "@/i18n/config";
import {
  PALETTE_PATHS,
  downloadThemeFile,
  loadThemePalette,
  themeEditorHref,
  themeFileUrl,
  type CloudTheme,
  type ThemePalette,
} from "./theme-data";

type ThemeMessages = (typeof markets)[Lang]["themes"];

/** 进入视口后才拉取主题文件（每个 id + 修订缓存一次），避免首屏为所有卡片发请求。 */
function useThemePalette(theme: CloudTheme) {
  const ref = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  const [loaded, setLoaded] = useState<{ key: string; palette: ThemePalette | null } | null>(null);
  const key = `${theme.id}:${theme.revision}`;

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          setVisible(true);
          io.disconnect();
        }
      },
      { rootMargin: "200px" },
    );
    io.observe(el);
    return () => io.disconnect();
  }, []);

  useEffect(() => {
    if (!visible) return;
    let alive = true;
    loadThemePalette(theme)
      .then((palette) => alive && setLoaded({ key, palette }))
      .catch(() => alive && setLoaded({ key, palette: null }));
    return () => {
      alive = false;
    };
  }, [visible, key]);

  return { ref, palette: loaded?.key === key ? loaded.palette : undefined };
}

function PaletteRow({ colors, label, title }: { colors: (string | undefined)[] | undefined; label: string; title: string }) {
  return (
    <div className="flex items-center gap-2">
      <span className="w-9 shrink-0 font-mono text-[10px] text-subtle">{label}</span>
      <div className="flex h-6 flex-1 overflow-hidden rounded-[4px] shadow-[0_0_0_1px_var(--line-strong)]">
        {PALETTE_PATHS.map((path, i) => {
          const color = colors?.[i];
          return color ? (
            <span key={path} title={`${title} · ${path.slice("colors.".length)} · ${color}`} className="flex-1" style={{ backgroundColor: color }} />
          ) : (
            <span key={path} className="flex-1 animate-pulse bg-inset" />
          );
        })}
      </div>
    </div>
  );
}

function Palette({ theme, t }: { theme: CloudTheme; t: ThemeMessages }) {
  const { ref, palette } = useThemePalette(theme);
  // 文件读取 / 解析失败：不渲染色板，下载与编辑器入口仍可用。
  if (palette === null) return <div ref={ref} />;
  return (
    <div ref={ref} className="mt-4">
      <div className="eyebrow-plain mb-2 text-[10px]">{t.palette}</div>
      <div className="flex flex-col gap-1.5">
        <PaletteRow colors={palette?.dark} label={t.mode.dark} title={t.mode.dark} />
        <PaletteRow colors={palette?.light} label={t.mode.light} title={t.mode.light} />
      </div>
    </div>
  );
}

export function ThemeCard({
  theme,
  index,
  t,
  lang,
}: {
  theme: CloudTheme;
  index: number;
  t: ThemeMessages;
  lang: Lang;
}) {
  return (
    <article
      data-reveal
      style={{ "--d": index % 6 } as CSSProperties}
      className="group flex flex-col p-5 transition-colors hover:bg-elev"
    >
      <div className="flex items-baseline justify-between gap-2">
        <h3 className="truncate text-[15px] font-semibold tracking-[-0.01em] text-fg">{theme.name}</h3>
        {theme.version && <span className="num shrink-0 font-mono text-[11px] text-subtle">v{theme.version}</span>}
      </div>
      <span className="mt-0.5 self-start truncate font-mono text-[11.5px] text-subtle">@{theme.author}</span>
      {theme.description && (
        <p className="mt-2.5 line-clamp-2 text-[13px] leading-relaxed text-muted">{theme.description}</p>
      )}
      {theme.tags.length > 0 && (
        <div className="mt-3 flex flex-wrap items-center gap-1">
          {theme.tags.slice(0, 4).map((tag) => (
            <span
              key={tag}
              className="inline-flex h-5 shrink-0 items-center rounded-[4px] px-1.5 font-mono text-[10.5px] text-subtle shadow-[inset_0_0_0_1px_var(--line)]"
            >
              {tag}
            </span>
          ))}
        </div>
      )}

      <Palette theme={theme} t={t} />

      <div className="mt-5 flex flex-1 items-end gap-2">
        <button
          type="button"
          onClick={() => {
            downloadThemeFile(theme).catch(() => window.open(themeFileUrl(theme.id, theme.revision), "_blank"));
          }}
          className="btn btn-sm btn-secondary flex-1"
        >
          <Download size={14} aria-hidden />
          {t.download}
        </button>
        <a href={themeEditorHref(theme, lang)} title={t.openInEditorTitle(theme.name)} className="btn btn-sm btn-ghost flex-1">
          <PencilRuler size={14} aria-hidden />
          {t.openInEditor}
        </a>
      </div>
    </article>
  );
}
