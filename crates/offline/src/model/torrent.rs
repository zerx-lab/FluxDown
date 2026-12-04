//! 种子文件：只收 `.torrent`，读到内存后按标准 base64 编码交给云端。

use std::{
    io::Read as _,
    path::{Path, PathBuf},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};

/// 云端接受的种子文件原始字节上限（4 MiB）。
pub(crate) const MAX_TORRENT_BYTES: u64 = 4 * 1024 * 1024;

/// 已读入内存、待提交的种子文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TorrentFile {
    pub(crate) path: PathBuf,
    /// 展示用文件名（已清掉控制字符与双向覆盖符）。
    pub(crate) name: String,
    /// 标准 base64（不换行）。
    pub(crate) base64: String,
}

/// 种子文件读取失败的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TorrentError {
    /// 超过 [`MAX_TORRENT_BYTES`]。
    TooLarge,
    /// 空文件。
    Empty,
    /// 打开或读取失败。
    Unreadable,
}

/// 路径的扩展名是 `.torrent`（大小写不敏感）。
pub(crate) fn is_torrent_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("torrent"))
}

/// 路径末段作展示名。
pub(crate) fn display_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy());
    super::text::sanitize(&name)
}

/// 编码一份已读入的种子字节；空与超限在这里拒绝。
pub(crate) fn encode(path: &Path, bytes: &[u8]) -> Result<TorrentFile, TorrentError> {
    if bytes.is_empty() {
        return Err(TorrentError::Empty);
    }
    if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_TORRENT_BYTES) {
        return Err(TorrentError::TooLarge);
    }
    Ok(TorrentFile {
        path: path.to_owned(),
        name: display_name(path),
        base64: STANDARD.encode(bytes),
    })
}

/// 读取并编码一个种子文件（阻塞 IO，放后台执行器里调用）。
///
/// 先看元数据长度，超限的文件不读；元数据不可信（特殊文件）时读取也只取上限加一字节。
pub(crate) fn read(path: &Path) -> Result<TorrentFile, TorrentError> {
    let mut file = std::fs::File::open(path).map_err(|_| TorrentError::Unreadable)?;
    let length = file.metadata().map_err(|_| TorrentError::Unreadable)?.len();
    if length > MAX_TORRENT_BYTES {
        return Err(TorrentError::TooLarge);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_TORRENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| TorrentError::Unreadable)?;
    encode(path, &bytes)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        std::env::temp_dir().join(format!(
            "fluxdown-offline-{}-{}-{tag}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn only_torrent_extension_passes() {
        assert!(is_torrent_path(Path::new("/a/b/Movie.torrent")));
        assert!(is_torrent_path(Path::new("x.TORRENT")));
        assert!(!is_torrent_path(Path::new("x.torrent.txt")));
        assert!(!is_torrent_path(Path::new("torrent")));
        assert!(!is_torrent_path(Path::new("x.torrentx")));
        assert!(!is_torrent_path(Path::new("")));
    }

    #[test]
    fn encode_is_standard_base64() {
        let file = encode(Path::new("/tmp/a.torrent"), b"d4:infod4:name1:aee").unwrap();
        assert_eq!(file.base64, "ZDQ6aW5mb2Q0Om5hbWUxOmFlZQ==");
        assert_eq!(file.name, "a.torrent");
    }

    #[test]
    fn encode_rejects_empty_and_oversized() {
        let path = Path::new("a.torrent");
        assert_eq!(encode(path, b""), Err(TorrentError::Empty));
        let at_limit = vec![0_u8; usize::try_from(MAX_TORRENT_BYTES).unwrap()];
        assert!(encode(path, &at_limit).is_ok());
        let over = vec![0_u8; usize::try_from(MAX_TORRENT_BYTES).unwrap() + 1];
        assert_eq!(encode(path, &over), Err(TorrentError::TooLarge));
    }

    #[test]
    fn display_name_strips_controls_and_overrides() {
        let name = display_name(Path::new("dir/evil\u{202E}gpj.torrent"));
        assert_eq!(name, "evilgpj.torrent");
    }

    #[test]
    fn read_round_trips_a_real_file_and_reports_missing_ones() {
        let path = temp_path("ok.torrent");
        std::fs::write(&path, b"hello").unwrap();
        let loaded = read(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(loaded.unwrap().base64, "aGVsbG8=");
        assert_eq!(
            read(&temp_path("missing.torrent")),
            Err(TorrentError::Unreadable)
        );
    }

    #[test]
    fn read_refuses_an_oversized_file_without_loading_it() {
        let path = temp_path("big.torrent");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_TORRENT_BYTES + 1).unwrap();
        drop(file);
        let result = read(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(result, Err(TorrentError::TooLarge));
    }
}
