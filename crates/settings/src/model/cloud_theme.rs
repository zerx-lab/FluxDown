//! 云端主题市场列表的搜索、明暗筛选与分页（纯函数）。

use fluxdown_protocol::CloudThemeDto;

/// 市场列表默认显示的主题数；其余由「加载全部」展开。
pub(crate) const MARKET_PAGE_SIZE: usize = 20;

/// 明暗筛选。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ModeFilter {
    #[default]
    All,
    Dark,
    Light,
}

impl ModeFilter {
    pub(crate) const ALL: [Self; 3] = [Self::All, Self::Dark, Self::Light];

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::All => "themeCloudFilterAll",
            Self::Dark => "themeModeDark",
            Self::Light => "themeModeLight",
        }
    }
}

/// 一个主题可放进的明暗模式；原文还在读取或读取失败时无法判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThemeModes {
    Known { dark: bool, light: bool },
    Loading,
    Failed,
}

/// 筛选后的市场列表。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarketView<'a> {
    /// 当前显示的主题（保持列表顺序）。
    pub shown: Vec<&'a CloudThemeDto>,
    /// 符合筛选的主题总数（含未显示的）。
    pub matching: usize,
    /// 按明暗筛选时原文仍在读取、暂无法判定的主题数。
    pub detecting: usize,
    /// 按明暗筛选时原文读取失败、无法判定的主题数。
    pub failed: usize,
}

/// 名称 / 作者 / 简介 / 标签任一包含 `query`（忽略大小写与首尾空白）的主题；空查询全部命中。
fn text_matches<'a>(
    themes: &'a [CloudThemeDto],
    query: &str,
) -> impl Iterator<Item = &'a CloudThemeDto> {
    let query = query.trim().to_lowercase();
    themes.iter().filter(move |theme| {
        if query.is_empty() {
            return true;
        }
        let hit = |text: &str| text.to_lowercase().contains(&query);
        hit(&theme.name)
            || hit(&theme.author)
            || theme.description.as_deref().is_some_and(hit)
            || theme.tags.iter().any(|tag| hit(tag))
    })
}

/// 按搜索词与明暗筛选列表；未展开全部时只显示前 [`MARKET_PAGE_SIZE`] 个。
/// 按明暗筛选时，模式未知的主题不显示，分别计入 `detecting` / `failed`。
pub(crate) fn market_view<'a>(
    themes: &'a [CloudThemeDto],
    query: &str,
    mode: ModeFilter,
    show_all: bool,
    modes_of: impl Fn(&CloudThemeDto) -> ThemeModes,
) -> MarketView<'a> {
    let mut view = MarketView {
        shown: Vec::new(),
        matching: 0,
        detecting: 0,
        failed: 0,
    };
    for theme in text_matches(themes, query) {
        let fits = match mode {
            ModeFilter::All => true,
            ModeFilter::Dark | ModeFilter::Light => match modes_of(theme) {
                ThemeModes::Known { dark, light } => {
                    if mode == ModeFilter::Dark {
                        dark
                    } else {
                        light
                    }
                }
                ThemeModes::Loading => {
                    view.detecting += 1;
                    false
                }
                ThemeModes::Failed => {
                    view.failed += 1;
                    false
                }
            },
        };
        if !fits {
            continue;
        }
        view.matching += 1;
        if show_all || view.shown.len() < MARKET_PAGE_SIZE {
            view.shown.push(theme);
        }
    }
    view
}

/// 需要读取原文的主题（列表顺序）：按明暗筛选时是全部搜索命中项（判定模式要原文），
/// 否则只是将要显示的那些（生成预览）。
pub(crate) fn preview_targets<'a>(
    themes: &'a [CloudThemeDto],
    query: &str,
    mode: ModeFilter,
    show_all: bool,
) -> Vec<&'a CloudThemeDto> {
    let matches = text_matches(themes, query);
    if mode == ModeFilter::All && !show_all {
        matches.take(MARKET_PAGE_SIZE).collect()
    } else {
        matches.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(id: &str, name: &str, tags: &[&str]) -> CloudThemeDto {
        CloudThemeDto {
            id: id.to_owned(),
            name: name.to_owned(),
            author: "fluxdown".to_owned(),
            description: Some("A calm palette".to_owned()),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            revision: 1,
            version: None,
            content_sha256: String::new(),
            updated_at: String::new(),
        }
    }

    fn ids(view: &MarketView<'_>) -> Vec<String> {
        view.shown.iter().map(|theme| theme.id.clone()).collect()
    }

    #[test]
    fn search_matches_name_author_description_and_tags_case_insensitively() {
        let themes = [
            theme("a", "Rosé Pine", &[]),
            theme("b", "Nord", &["Arctic"]),
            theme("c", "深海", &[]),
        ];
        let all = |_: &CloudThemeDto| ThemeModes::Loading;
        let search = |query| ids(&market_view(&themes, query, ModeFilter::All, false, all));
        assert_eq!(search("  ROSÉ "), ["a"]);
        assert_eq!(search("arctic"), ["b"]);
        assert_eq!(search("深"), ["c"]);
        assert_eq!(search("FLUXDOWN"), ["a", "b", "c"], "author");
        assert_eq!(search("calm"), ["a", "b", "c"], "description");
        assert!(search("solarized").is_empty());
        assert_eq!(search(""), ["a", "b", "c"]);
    }

    #[test]
    fn mode_filter_hides_unknown_themes_and_counts_them() {
        let themes = [
            theme("dark", "A", &[]),
            theme("both", "B", &[]),
            theme("light", "C", &[]),
            theme("loading", "D", &[]),
            theme("failed", "E", &[]),
        ];
        let modes = |theme: &CloudThemeDto| match theme.id.as_str() {
            "dark" => ThemeModes::Known {
                dark: true,
                light: false,
            },
            "both" => ThemeModes::Known {
                dark: true,
                light: true,
            },
            "light" => ThemeModes::Known {
                dark: false,
                light: true,
            },
            "loading" => ThemeModes::Loading,
            _ => ThemeModes::Failed,
        };
        let dark = market_view(&themes, "", ModeFilter::Dark, false, modes);
        assert_eq!(ids(&dark), ["dark", "both"]);
        assert_eq!((dark.matching, dark.detecting, dark.failed), (2, 1, 1));
        let light = market_view(&themes, "", ModeFilter::Light, false, modes);
        assert_eq!(ids(&light), ["both", "light"]);
        // 不按明暗筛选时模式未知不影响显示，也不计数。
        let all = market_view(&themes, "", ModeFilter::All, false, modes);
        assert_eq!((all.matching, all.detecting, all.failed), (5, 0, 0));
    }

    #[test]
    fn only_the_first_page_is_shown_until_all_are_loaded() {
        let themes: Vec<CloudThemeDto> = (0..MARKET_PAGE_SIZE + 5)
            .map(|index| theme(&index.to_string(), "T", &[]))
            .collect();
        let known = |_: &CloudThemeDto| ThemeModes::Known {
            dark: true,
            light: false,
        };
        let page = market_view(&themes, "", ModeFilter::All, false, known);
        assert_eq!(
            (page.shown.len(), page.matching),
            (MARKET_PAGE_SIZE, MARKET_PAGE_SIZE + 5)
        );
        let everything = market_view(&themes, "", ModeFilter::All, true, known);
        assert_eq!(everything.shown.len(), MARKET_PAGE_SIZE + 5);

        // 只为将显示的主题生成预览；按明暗筛选时需要读取全部搜索命中项。
        assert_eq!(
            preview_targets(&themes, "", ModeFilter::All, false).len(),
            MARKET_PAGE_SIZE
        );
        assert_eq!(
            preview_targets(&themes, "", ModeFilter::Dark, false).len(),
            MARKET_PAGE_SIZE + 5
        );
    }
}
