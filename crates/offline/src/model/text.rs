//! 不可信文本的展示整形：清控制字符与双向覆盖符，按显示宽度做中间省略并保留扩展名。
//!
//! 任务名与文件路径来自下载来源的元数据，可能超长、含换行、RTL 覆盖符或 emoji 序列。
//! 列表里的单行文本由 GPUI 的 `text_ellipsis_middle` 按真实宽度截断；这里的整形用于
//! 没有固定宽度的位置（提示、对话框说明），截断点保证落在字符簇边界上。

/// 省略号。
const ELLIPSIS: char = '…';
/// 复合扩展名（`.tar.gz`）的第二段。
const COMPOUND_TAILS: [&str; 7] = ["gz", "bz2", "xz", "zst", "lz", "lzma", "z"];
/// 超过这个长度的「点后文本」不当作扩展名。
const MAX_EXTENSION_CHARS: usize = 8;

/// 去掉双向覆盖 / 隔离符（用于伪装文件名的 `U+202E` 一类），控制字符（含换行）换成空格并 trim。
pub(crate) fn sanitize(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter_map(|c| match c {
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => None,
            c if c.is_control() => Some(' '),
            c => Some(c),
        })
        .collect();
    cleaned.trim().to_owned()
}

/// 任务的展示名：清理后的任务名，为空时退回来源链接；都没有时返回空串。
pub(crate) fn task_title(name: &str, url: Option<&str>) -> String {
    let name = sanitize(name);
    if !name.is_empty() {
        return name;
    }
    url.map(sanitize).unwrap_or_default()
}

/// 单个字符的显示列宽：组合符 / 连接符 / 变体选择符为 0，东亚宽字符与 emoji 为 2。
fn char_width(c: char) -> usize {
    match u32::from(c) {
        0x0300..=0x036F
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200B..=0x200F
        | 0x20D0..=0x20FF
        | 0x3099..=0x309A
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0x1F3FB..=0x1F3FF
        | 0xE0020..=0xE007F => 0,
        0x1100..=0x115F
        | 0x2E80..=0x3098
        | 0x309B..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x1FA70..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// 文本的显示列宽。
pub(crate) fn text_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// 在 `index` 之前截断是否安全：不能把组合符、变体选择符或连接符连着的字符与前一字符拆开。
fn can_cut_before(chars: &[char], index: usize) -> bool {
    index == 0
        || index >= chars.len()
        || (char_width(chars[index]) > 0 && chars[index - 1] != '\u{200D}')
}

/// 从头部取不超过 `budget` 列的字符数。
fn prefix_len(chars: &[char], budget: usize) -> usize {
    let mut used = 0;
    let mut end = 0;
    for (index, c) in chars.iter().enumerate() {
        used += char_width(*c);
        if used > budget {
            break;
        }
        end = index + 1;
    }
    while end > 0 && !can_cut_before(chars, end) {
        end -= 1;
    }
    end
}

/// 从尾部取不超过 `budget` 列的字符，返回起始下标。
fn suffix_start(chars: &[char], budget: usize) -> usize {
    let mut used = 0;
    let mut start = chars.len();
    for (index, c) in chars.iter().enumerate().rev() {
        used += char_width(*c);
        if used > budget {
            break;
        }
        start = index;
    }
    while start < chars.len() && !can_cut_before(chars, start) {
        start += 1;
    }
    start
}

/// 中间省略：超过 `max_width` 列时保留头尾、中间换成 `…`。
fn ellipsize_middle(text: &str, max_width: usize) -> String {
    if text_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let budget = max_width - 1;
    let tail_budget = budget / 2;
    let head_len = prefix_len(&chars, budget - tail_budget);
    let tail_start = suffix_start(&chars, tail_budget).max(head_len);
    let mut out: String = chars[..head_len].iter().collect();
    out.push(ELLIPSIS);
    out.extend(&chars[tail_start..]);
    out
}

/// 拆成（主干，扩展名含前导点）。`.tar.gz` 一类复合扩展名整体算扩展名；
/// 无扩展名、隐藏文件（`.bashrc`）与过长的点后文本返回空扩展名。
fn split_extension(name: &str) -> (&str, &str) {
    let lower = name.to_ascii_lowercase();
    let Some(dot) = lower.rfind('.').filter(|dot| *dot > 0) else {
        return (name, "");
    };
    let tail = lower.get(dot + 1..).unwrap_or_default();
    let compound = COMPOUND_TAILS.contains(&tail)
        && lower.get(..dot).is_some_and(|stem| stem.ends_with(".tar"));
    if compound
        && let Some(split) = dot
            .checked_sub(".tar".len())
            .and_then(|start| name.split_at_checked(start))
    {
        return split;
    }
    let valid = !tail.is_empty()
        && tail.chars().count() <= MAX_EXTENSION_CHARS
        && tail.chars().all(char::is_alphanumeric);
    if valid {
        name.split_at_checked(dot).unwrap_or((name, ""))
    } else {
        (name, "")
    }
}

/// 文件名 / 任务名省略：只省略主干的中间，扩展名保留；扩展名本身占去大半宽度时整体中间省略。
pub(crate) fn ellipsize_name(name: &str, max_width: usize) -> String {
    if text_width(name) <= max_width {
        return name.to_owned();
    }
    let (stem, extension) = split_extension(name);
    let extension_width = text_width(extension);
    if extension.is_empty() || extension_width + 4 > max_width {
        return ellipsize_middle(name, max_width);
    }
    let mut out = ellipsize_middle(stem, max_width - extension_width);
    out.push_str(extension);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_falls_back_to_the_source_link() {
        assert_eq!(
            task_title("  ubuntu.iso\n", Some("https://a/b")),
            "ubuntu.iso"
        );
        assert_eq!(
            task_title(" \u{202e}\n", Some(" https://a/b ")),
            "https://a/b"
        );
        assert_eq!(task_title("", None), "");
    }

    #[test]
    fn sanitize_strips_overrides_and_flattens_control_characters() {
        assert_eq!(sanitize("a\nb\tc"), "a b c");
        assert_eq!(sanitize("evil\u{202E}gpj.exe"), "evilgpj.exe");
        assert_eq!(sanitize("  \u{2066}x\u{2069}  "), "x");
        assert_eq!(sanitize(""), "");
    }

    #[test]
    fn width_counts_wide_and_zero_width_characters() {
        assert_eq!(text_width("abc"), 3);
        assert_eq!(text_width("中文"), 4);
        assert_eq!(text_width("e\u{301}"), 1);
        assert_eq!(text_width("👨\u{200D}👩"), 4);
    }

    #[test]
    fn short_text_is_untouched_and_zero_budget_is_empty() {
        assert_eq!(ellipsize_middle("short", 10), "short");
        assert_eq!(ellipsize_middle("anything", 0), "");
        assert_eq!(ellipsize_middle("", 5), "");
    }

    #[test]
    fn middle_ellipsis_keeps_head_and_tail_within_budget() {
        let out = ellipsize_middle("abcdefghijklmnopqrstuvwxyz", 10);
        assert!(text_width(&out) <= 10, "{out}");
        assert!(out.starts_with("abcde"), "{out}");
        assert!(out.ends_with("wxyz"), "{out}");
        assert!(out.contains('…'));
    }

    #[test]
    fn cjk_budget_is_counted_in_columns() {
        let out = ellipsize_middle("这是一个非常非常长的文件名称", 12);
        assert!(text_width(&out) <= 12, "{out}");
        assert!(out.contains('…'));
    }

    #[test]
    fn emoji_sequences_and_combining_marks_are_never_split() {
        let family = "👨\u{200D}👩\u{200D}👧";
        let text = format!("{family}{family}{family}{family}");
        for budget in 1..text_width(&text) {
            let out = ellipsize_middle(&text, budget);
            assert!(!out.contains("\u{200D}…"), "{budget}: {out}");
            assert!(!out.contains("…\u{200D}"), "{budget}: {out}");
            assert!(!out.starts_with('\u{200D}'), "{budget}: {out}");
        }
        let accented = "e\u{301}".repeat(30);
        for budget in 1..40 {
            let out = ellipsize_middle(&accented, budget);
            assert!(!out.starts_with('\u{301}'), "{budget}: {out}");
            assert!(!out.contains("…\u{301}"), "{budget}: {out}");
        }
    }

    #[test]
    fn rtl_text_is_cut_on_character_boundaries() {
        let text = "مرحبا بالعالم هذا اسم ملف طويل جدا.txt";
        let out = ellipsize_name(text, 16);
        assert!(text_width(&out) <= 16, "{out}");
        assert!(out.ends_with(".txt"), "{out}");
    }

    #[test]
    fn extensions_are_split_including_compound_ones() {
        assert_eq!(split_extension("movie.mkv"), ("movie", ".mkv"));
        assert_eq!(split_extension("backup.tar.gz"), ("backup", ".tar.gz"));
        assert_eq!(split_extension("BACKUP.TAR.XZ"), ("BACKUP", ".TAR.XZ"));
        assert_eq!(split_extension("README"), ("README", ""));
        assert_eq!(split_extension(".bashrc"), (".bashrc", ""));
        assert_eq!(split_extension("trailing."), ("trailing.", ""));
        assert_eq!(
            split_extension("weird.this-is-not-an-extension"),
            ("weird.this-is-not-an-extension", "")
        );
        assert_eq!(split_extension("文件.种子"), ("文件", ".种子"));
    }

    #[test]
    fn names_keep_their_extension_when_shortened() {
        let out = ellipsize_name("Some.Very.Long.Release.Name.2026.1080p.WEB-DL.mkv", 24);
        assert!(text_width(&out) <= 24, "{out}");
        assert!(out.ends_with(".mkv"), "{out}");
        let out = ellipsize_name("very-long-archive-name-with-many-parts.tar.gz", 20);
        assert!(out.ends_with(".tar.gz"), "{out}");
        assert!(text_width(&out) <= 20, "{out}");
    }

    #[test]
    fn name_without_extension_falls_back_to_middle_ellipsis() {
        let out = ellipsize_name(&"x".repeat(80), 20);
        assert_eq!(text_width(&out), 20);
        assert!(out.contains('…'));
    }

    #[test]
    fn oversized_extension_does_not_leave_the_stem_empty() {
        let out = ellipsize_name("a.abcdefgh", 6);
        assert!(text_width(&out) <= 6, "{out}");
    }
}
