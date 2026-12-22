//! Extension rules for filename evidence carried in download requests.

/// Whether the last dotted suffix looks like an extension rather than a path or version fragment.
pub fn has_plausible_extension(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        (1..=10).contains(&ext.len()) && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// Script and web-page suffixes describe an endpoint, not the returned file type.
pub fn is_script_endpoint_name(name: &str) -> bool {
    const SCRIPT_EXTENSIONS: &[&str] = &[
        "php", "asp", "aspx", "jsp", "jspx", "cgi", "pl", "do", "action", "html", "htm", "shtml",
    ];
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        SCRIPT_EXTENSIONS
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
    })
}

/// A typed suffix includes at least one ASCII letter; pure digits are often dates or versions.
fn has_typed_extension(name: &str) -> bool {
    has_plausible_extension(name)
        && name
            .rsplit('.')
            .next()
            .is_some_and(|ext| ext.bytes().any(|byte| byte.is_ascii_alphabetic()))
}

// A dotfile's full name is significant, even when its suffix is long or non-ASCII.
pub(super) fn is_dotfile(name: &str) -> bool {
    name.strip_prefix('.')
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('.'))
}

pub fn needs_type_extension(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && !is_dotfile(name) && !has_typed_extension(name)
}

/// Extract a usable reference suffix, preserving compressed tar suffixes like `tar.gz`.
pub fn reference_extension(name: &str) -> Option<&str> {
    let name = name.trim().rsplit(['/', '\\']).next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || !has_typed_extension(name) || is_script_endpoint_name(name) {
        return None;
    }
    let stem = stem.as_bytes();
    if stem.len() > 4 && stem[stem.len() - 4..].eq_ignore_ascii_case(b".tar") {
        return Some(&name[stem.len() - 3..]);
    }
    Some(ext)
}

/// Append type evidence without overwriting an explicit suffix or normalizing the filename.
pub fn append_type_extension(name: &str, ext: &str) -> Option<String> {
    if !needs_type_extension(name)
        || ext.is_empty()
        || ext.eq_ignore_ascii_case("html")
        || ext.eq_ignore_ascii_case("htm")
    {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let ext_lower = ext.to_ascii_lowercase();
    if lower.ends_with(&format!(".{ext_lower}")) || lower.contains(&format!(".{ext_lower}.")) {
        return None;
    }
    let base = name.trim().trim_end_matches('.');
    (!base.is_empty()).then(|| format!("{base}.{ext}"))
}
