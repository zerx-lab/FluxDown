//! 文件名清洗：路径分隔符 / Windows 非法字符 / 保留设备名 / 双向控制符 / 长度。

/// 文件名单组件的最大字节数（F051）。
///
/// 大多数文件系统（ext4/APFS/NTFS）的单路径组件上限为 255 字节；这里取 200
/// 作为保守预算，给 `.fdownloading` 临时后缀（13 字节）及未来可能的 dedup
/// `" (NN)"` 后缀留出余量。超长的 Content-Disposition / URL 段若原样放行，
/// `save_dir.join(name) + ".fdownloading"` 会触顶导致 create 报 ENAMETOOLONG，
/// 下载以晦涩 OS 错误失败。多字节 CJK 约 66 字即可触及 200 字节。
pub(crate) const MAX_FILENAME_BYTES: usize = 200;

pub(crate) const FLAT_STORAGE_ANCHOR: &str = ".fluxdown-bt-storage-anchor";

// Finder 元数据可被空目录清理移除；BT 存储锚点由引擎独占。二者沿用旧版去点名。
pub(crate) fn is_reserved_dotfile(name: &str) -> bool {
    name.eq_ignore_ascii_case(".DS_Store") || name.eq_ignore_ascii_case(FLAT_STORAGE_ANCHOR)
}

/// Windows 保留设备名（不区分大小写，比较时取扩展名前的 stem）。
///
/// 在 Windows 上创建这些名字（无论是否带扩展名，如 `CON`、`NUL.txt`）会失败
/// 或行为异常。本项目主要目标平台为 Windows，故统一在文件名出口处规避。
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 单路径组件在主流文件系统（ext4/APFS/NTFS）上的最大字节数。
const FS_MAX_COMPONENT_BYTES: usize = 255;

/// 是否为跨平台路径组件中应被替换或删除的非法/隐形字符。
fn is_illegal_or_invisible_char(c: char) -> bool {
    matches!(
        c,
        '<' | '>'
            | ':'
            | '"'
            | '/'
            | '\\'
            | '|'
            | '?'
            | '*'
            | '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{200B}'
    ) || c.is_control()
}

/// 扩展名前的 stem 是否命中 Windows 保留设备名。
fn is_windows_reserved_stem(name: &str) -> bool {
    let stem = name.split_once('.').map_or(name, |(s, _)| s);
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|r| stem.eq_ignore_ascii_case(r))
}

/// 判断 `name` 是否已经是跨平台（含 Windows）合法的单路径组件。
///
/// 允许去重后缀（如 `"Name (1)"`）把长度推到 `201..=255` 字节，因此上限按文件系统组件上限
/// 255 字节判定，而非 [`MAX_FILENAME_BYTES`]（200）。
pub fn is_safe_filename_component(name: &str) -> bool {
    if name.is_empty() || name.len() > FS_MAX_COMPONENT_BYTES {
        return false;
    }
    if name.starts_with(' ') || name.starts_with("..") || name.ends_with(['.', ' ']) {
        return false;
    }
    if name.chars().any(is_illegal_or_invisible_char) {
        return false;
    }
    !is_reserved_dotfile(name) && !is_windows_reserved_stem(name)
}

/// 单个路径组件是否会被文件系统解析成「当前 / 上级目录」。
///
/// 只判组件本身，路径分隔符由调用方另行拒绝。Windows 会剥掉组件尾部的 `.` 与空格，
/// 因此 `..`、`.. `、`...` 都按目录引用处理；`a...b.mp4` 这类名字中间的连续点只是普通字符。
pub fn is_dot_directory_component(name: &str) -> bool {
    name.contains('.') && name.chars().all(|c| c == '.' || c == ' ')
}

/// Remove or replace characters that are illegal in file names on Windows/macOS/Linux.
///
/// 额外保证（F051）：
///   - 规避 Windows 保留设备名（CON/PRN/AUX/NUL/COM1-9/LPT1-9）——在 stem 前
///     加下划线；
///   - 双向控制符（U+061C、U+200E/F、U+202A–202E、U+2066–2069）替换为 `_`，U+FEFF / U+200B 删除；
///   - 把结果按字节截断到 [`MAX_FILENAME_BYTES`]，截断在 char 边界进行，避免
///     切断多字节 CJK 字符。
pub fn sanitize_filename(name: &str) -> String {
    sanitize_component(name, true)
}

// 子目录仍剥离前导点，不能因允许下载点文件而把文件写入隐藏目录。
pub(crate) fn sanitize_directory_name(name: &str) -> String {
    sanitize_component(name, false)
}

fn sanitize_component(name: &str, allow_dotfile: bool) -> String {
    let mut s: String = name
        .chars()
        .filter_map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => Some('_'),
            c if c.is_control() => Some('_'),
            // 双向控制符会让 `invoice\u{202E}fdp.exe` 在界面上显示成 `invoiceexe.pdf`。
            '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}' => Some('_'),
            // BOM / 零宽空格不可见，只会制造「看起来相同」的不同文件名；ZWJ 保留（emoji 序列）。
            '\u{FEFF}' | '\u{200B}' => None,
            c => Some(c),
        })
        .collect();
    s.truncate(s.trim_end_matches(['.', ' ']).len());
    let trimmed = s.trim_start_matches(' ');
    let trimmed = if allow_dotfile && super::is_dotfile(trimmed) {
        trimmed
    } else {
        trimmed.trim_start_matches(['.', ' '])
    };
    if trimmed.is_empty() {
        return "download".to_string();
    }
    let start = s.len() - trimmed.len();
    if start > 0 {
        s.replace_range(..start, "");
    }
    truncate_component(&mut s);
    if s.is_empty() {
        return "download".to_string();
    }
    if is_reserved_dotfile(&s) {
        s.remove(0);
    }
    // 截断也可能令原本合法的 stem 恰好变成 CON、COM1 等设备名。
    if is_windows_reserved_stem(&s) {
        s.insert(0, '_');
        truncate_component(&mut s);
    }
    s
}

fn truncate_component(s: &mut String) {
    if s.len() > MAX_FILENAME_BYTES {
        // 点文件的首点不是扩展名分隔符。后缀过长、连首个正文字符都放不下时，
        // 按整体截断，不能只留下扩展名或把普通文件变成点文件。
        let ext_start = s.rfind('.').unwrap_or(s.len());
        let budget = MAX_FILENAME_BYTES.saturating_sub(s.len() - ext_start);
        let cut = s.floor_char_boundary(budget);
        if cut > usize::from(s.starts_with('.')) {
            s.replace_range(cut..ext_start, "");
        } else {
            s.truncate(s.floor_char_boundary(MAX_FILENAME_BYTES));
        }
        s.truncate(s.trim_end_matches(['.', ' ']).len());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::sanitize_filename;

    // -----------------------------------------------------------------------
    // sanitize_filename
    // -----------------------------------------------------------------------

    #[test]
    fn sanitize_replaces_illegal_chars() {
        assert_eq!(sanitize_filename("file<1>:2.txt"), "file_1__2.txt");
    }

    #[test]
    fn sanitize_replaces_all_special_chars() {
        assert_eq!(
            sanitize_filename(r#"a<b>c:d"e/f\g|h?i*j"#),
            "a_b_c_d_e_f_g_h_i_j"
        );
    }

    #[test]
    fn sanitize_strips_multiple_leading_dots_and_trailing_dots_and_spaces() {
        assert_eq!(sanitize_filename("...file..."), "file");
        assert_eq!(sanitize_filename("  file  "), "file");
        assert_eq!(sanitize_filename("..file.."), "file");
    }

    #[test]
    fn dotfiles_survive_sanitizing_and_validation() {
        for name in [".gitattributes", ".env.local", ".配置", ".gitignore"] {
            assert_eq!(sanitize_filename(name), name);
            assert!(super::is_safe_filename_component(name));
        }
        assert_eq!(sanitize_filename(" .env. "), ".env");
        for name in [".", "..", ". .", "..file"] {
            assert!(!super::is_safe_filename_component(name));
            assert!(!sanitize_filename(name).starts_with('.'));
        }
    }

    #[test]
    fn long_dotfiles_keep_their_stem_and_fit_the_byte_budget() {
        for suffix in ["", ".json"] {
            let name = format!(".{}{suffix}", "永".repeat(100));
            let clean = sanitize_filename(&name);
            assert!(clean.starts_with(".永") && clean.ends_with(suffix));
            assert!(clean.len() <= super::MAX_FILENAME_BYTES);
            assert_eq!(sanitize_filename(&clean), clean);
        }
        let huge_suffix = format!("a.{}", "b".repeat(250));
        assert_eq!(
            sanitize_filename(&huge_suffix),
            format!("a.{}", "b".repeat(198))
        );
    }

    #[test]
    fn dotfiles_cannot_claim_metadata_or_collapse_to_invalid_names() {
        for reserved in [".DS_Store", ".FLUXDOWN-BT-STORAGE-ANCHOR"] {
            assert!(!super::is_safe_filename_component(reserved));
            assert_eq!(
                sanitize_filename(reserved),
                reserved.trim_start_matches('.')
            );
        }
        for input in [
            format!(".{}永", " ".repeat(197)),
            format!(".{}x", " ".repeat(199)),
            format!("CONx.{}", "a".repeat(196)),
            format!("Com1x.{}", "b".repeat(195)),
        ] {
            let clean = sanitize_filename(&input);
            assert!(super::is_safe_filename_component(&clean), "{clean:?}");
            assert!(clean.len() <= super::MAX_FILENAME_BYTES);
            assert_eq!(sanitize_filename(&clean), clean);
        }
    }

    #[test]
    fn sanitize_empty_and_only_dots() {
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("..."), "download");
        assert_eq!(sanitize_filename("   "), "download");
    }

    #[test]
    fn sanitize_control_characters() {
        assert_eq!(sanitize_filename("file\x00name\x1F.txt"), "file_name_.txt");
    }

    #[test]
    fn sanitize_blocks_path_traversal() {
        // 安全回归：用户/API 显式提供的 file_name（RPC `out` / 管理 API file_name /
        // 浏览器接管）经 sanitize_filename 后必须不含路径分隔符，且不是绝对路径，
        // 否则 save_dir.join(name) 会穿越 save_dir 落盘任意路径。
        for evil in [
            "../../../etc/passwd",
            "..\\..\\Windows\\System32\\evil.exe",
            "/etc/passwd",
            "C:\\Windows\\evil.exe",
            "foo/../bar",
        ] {
            let safe = sanitize_filename(evil);
            let p = std::path::Path::new(&safe);
            assert!(
                !safe.contains('/') && !safe.contains('\\'),
                "sanitized {evil:?} → {safe:?} still contains a path separator"
            );
            assert!(
                !p.is_absolute(),
                "sanitized {evil:?} → {safe:?} is still an absolute path"
            );
            assert!(
                p.components().count() == 1,
                "sanitized {evil:?} → {safe:?} resolves to multiple path components"
            );
        }
    }

    #[test]
    fn sanitize_preserves_unicode() {
        assert_eq!(sanitize_filename("文件下载.zip"), "文件下载.zip");
        assert_eq!(sanitize_filename("ファイル.tar.gz"), "ファイル.tar.gz");
    }

    #[test]
    fn sanitize_windows_reserved_names() {
        // F051: Windows 保留设备名（含/不含扩展名、混合大小写）应加下划线规避。
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("NUL.txt"), "_NUL.txt");
        assert_eq!(sanitize_filename("com1"), "_com1");
        assert_eq!(sanitize_filename("LpT9.log"), "_LpT9.log");
        assert_eq!(sanitize_filename("Aux.tar.gz"), "_Aux.tar.gz");
        // 非保留名不受影响（仅 stem 完全匹配才规避）。
        assert_eq!(sanitize_filename("CONSOLE.txt"), "CONSOLE.txt");
        assert_eq!(sanitize_filename("COM10.txt"), "COM10.txt");
    }

    #[test]
    fn sanitize_truncates_overlong_names_at_char_boundary() {
        // F051: 超过 200 字节的名字应截断，且保留扩展名、不切断多字节字符。
        let long_ascii = format!("{}.bin", "a".repeat(300));
        let out = sanitize_filename(&long_ascii);
        assert!(out.len() <= 200, "ascii truncated len = {}", out.len());
        assert!(out.ends_with(".bin"), "extension preserved: {out}");

        // 多字节 CJK：每个 '永' 3 字节，120 个 = 360 字节。
        let long_cjk = format!("{}.mp4", "永".repeat(120));
        let out = sanitize_filename(&long_cjk);
        assert!(out.len() <= 200, "cjk truncated len = {}", out.len());
        assert!(out.ends_with(".mp4"), "extension preserved: {out}");
        // 截断必须落在 char 边界——能成功重新解析为合法 UTF-8（String 本身保证）。
        assert!(out.starts_with('永'));

        // 未超限的名字原样返回。
        assert_eq!(sanitize_filename("short.txt"), "short.txt");
    }

    #[test]
    fn sanitize_replaces_bidi_controls() {
        // 防 `invoice\u{202E}fdp.exe` 在界面上伪装成 `invoiceexe.pdf`。
        assert_eq!(
            sanitize_filename("invoice\u{202E}fdp.exe"),
            "invoice_fdp.exe"
        );
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert_eq!(
                sanitize_filename(&format!("a{c}b.txt")),
                "a_b.txt",
                "U+{:04X}",
                c as u32
            );
        }
    }

    #[test]
    fn sanitize_removes_invisible_and_keeps_zwj() {
        assert_eq!(sanitize_filename("\u{FEFF}a\u{200B}b.txt"), "ab.txt");
        // ZWJ 是 emoji 序列的组成部分，必须保留。
        let family = "\u{1F468}\u{200D}\u{1F469}.png";
        assert_eq!(sanitize_filename(family), family);
    }

    #[test]
    fn is_safe_filename_component_validates_cross_platform_rules() {
        use super::is_safe_filename_component;

        assert!(is_safe_filename_component("Movie Pack"));
        assert!(is_safe_filename_component("Movie Pack (1)"));
        // 201..=255 字节的合法去重名仍允许。
        let dedup_long = format!("{} (1)", "a".repeat(200));
        assert_eq!(dedup_long.len(), 204);
        assert!(is_safe_filename_component(&dedup_long));

        assert!(!is_safe_filename_component(""));
        assert!(!is_safe_filename_component(&"a".repeat(256)));
        assert!(!is_safe_filename_component(
            "Resident Evil Requiem: Deluxe Edition (3 DLCs/Bonuses)"
        ));
        assert!(!is_safe_filename_component("CON"));
        assert!(!is_safe_filename_component("nul.txt"));
        assert!(!is_safe_filename_component("trailing."));
        assert!(!is_safe_filename_component(" leading"));
        assert!(!is_safe_filename_component("a\u{202E}b.txt"));
    }

    #[test]
    fn dot_directory_component_matches_only_dot_and_space_names() {
        use super::is_dot_directory_component;

        for name in [".", "..", "...", ".. ", ". .", " .."] {
            assert!(is_dot_directory_component(name), "{name:?}");
        }
        for name in ["", " ", "a..b", "んぉ...!!.mp4", "..a", "a..", ".hidden"] {
            assert!(!is_dot_directory_component(name), "{name:?}");
        }
    }
}
