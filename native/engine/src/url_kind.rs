//! 按 URL 判定下载协议。

pub fn is_dash_url(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    let path = path.split('#').next().unwrap_or(path);
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".mpd")
}

/// 目录来源专用的地址（WebDAV / SFTP / FTPS），由 `subscription_local` 的传输实现下载。
pub(crate) fn remote_url(raw: &str) -> bool {
    raw.split_once("://").is_some_and(|(scheme, _)| {
        ["dav", "davs", "sftp", "ftps"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    })
}

/// Determine if a URL uses the FTP protocol (case-insensitive).
pub(crate) fn is_ftp_url(url: &str) -> bool {
    if remote_url(url) {
        return true;
    }
    url.get(..6)
        .map(|prefix| prefix.eq_ignore_ascii_case("ftp://"))
        .unwrap_or(false)
}

/// Check if a URL points to an HLS manifest (`.m3u8` or `.m3u` extension).
/// Case-insensitive, ignores query parameters and fragments.
pub fn is_hls_url(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    let path = path.split('#').next().unwrap_or(path);
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".m3u8") || lower.ends_with(".m3u")
}

/// 任务的下载协议类别（决定哪些改写合法）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolKind {
    Http,
    Ftp,
    Hls,
    Dash,
}

impl ProtocolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProtocolKind::Http => "http",
            ProtocolKind::Ftp => "ftp",
            ProtocolKind::Hls => "hls",
            ProtocolKind::Dash => "dash",
        }
    }
}

pub(crate) fn protocol_kind_for_source(
    url: &str,
    has_audio_track: bool,
    hls_hint: bool,
) -> ProtocolKind {
    if is_ftp_url(url) {
        ProtocolKind::Ftp
    } else if hls_hint || is_hls_url(url) {
        ProtocolKind::Hls
    } else if is_dash_url(url) || has_audio_track {
        ProtocolKind::Dash
    } else {
        ProtocolKind::Http
    }
}
