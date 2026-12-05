//! BT 来源的文件清单：从解析好的种子得出要登记的文件（序号、展示路径、大小）。
//!
//! 文件序号 = 种子内下标（含 BEP 47 padding 在内计数，padding 本身不登记）。多文件种子的展示路径以种子名
//! （`info.name`）为容器目录、保留种子里的嵌套目录层级；单文件种子的路径就是文件名。节点不按这些路径落盘
//! （窗口存储按「文件序号 / 分片号」暂存），它们只登记给服务端，取回时由客户端在保存目录下重建同样的层级，
//! 所以任何不安全的路径（`..`、绝对路径、空分量、反斜杠）整任务拒绝，而不是悄悄改名。

use fluxdown_engine::bt_window::ParsedTorrent;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("来源包含不安全的文件路径: {0}")]
    UnsafePath(String),
}

/// 一个待登记的文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLayout {
    pub idx: u32,
    /// 展示路径（`/` 分隔，多文件种子带种子名根目录）。
    pub path: String,
    pub size: u64,
}

/// 文件名 / 种子内路径必须是安全的相对路径（不含 `..`、绝对路径、空分量、反斜杠）。
///
/// # Errors
/// 路径不安全。
pub fn check_relative_path(path: &str) -> Result<(), SourceError> {
    let unsafe_path = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if unsafe_path {
        return Err(SourceError::UnsafePath(path.to_owned()));
    }
    Ok(())
}

/// 一个种子解出的、登记文件清单所需的全部信息（与取数驱动无关）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentFiles {
    /// info 字典的 `private` 标志（BEP 27）。
    pub private: bool,
    /// 待登记的文件（序号是种子内下标，跳过 padding；多文件种子的路径带种子名作容器目录）。
    pub files: Vec<FileLayout>,
}

/// 待登记的文件清单。多文件种子没有名字时以 info hash 作容器目录（BEP 3 要求有名字，缺了也不该拒收）。
/// 没有非 padding 文件返回 `None`。
///
/// # Errors
/// 种子里有不安全的路径（含不安全的种子名）。
pub fn torrent_files(parsed: &ParsedTorrent) -> Result<Option<TorrentFiles>, SourceError> {
    let real: Vec<(usize, u64, &str)> = parsed
        .geometry
        .files()
        .iter()
        .zip(&parsed.paths)
        .enumerate()
        .filter(|(_, (file, _))| !file.padding)
        .map(|(index, (file, path))| (index, file.len, path.as_str()))
        .collect();
    if real.is_empty() {
        return Ok(None);
    }
    let container = (real.len() > 1).then(|| {
        parsed
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&parsed.info_hash)
    });
    if let Some(name) = container {
        check_relative_path(name)?;
    }
    let mut files = Vec::with_capacity(real.len());
    for (index, size, path) in real {
        check_relative_path(path)?;
        let idx = u32::try_from(index).map_err(|_| SourceError::UnsafePath(path.to_owned()))?;
        files.push(FileLayout {
            idx,
            path: match container {
                Some(name) => format!("{name}/{path}"),
                None => path.to_owned(),
            },
            size,
        });
    }
    Ok(Some(TorrentFiles {
        private: parsed.private,
        files,
    }))
}

#[cfg(test)]
mod tests {
    use fluxdown_engine::bt_window::geometry::{GeoFile, TorrentGeometry};

    use super::*;

    fn parsed(name: Option<&str>, files: &[(&str, u64, bool)]) -> ParsedTorrent {
        let mut offset = 0;
        let geo: Vec<GeoFile> = files
            .iter()
            .map(|(_, len, padding)| {
                let file = GeoFile {
                    offset,
                    len: *len,
                    padding: *padding,
                };
                offset += len;
                file
            })
            .collect();
        let pieces = u32::try_from(offset.div_ceil(16).max(1)).unwrap_or(1);
        ParsedTorrent {
            geometry: TorrentGeometry::new(16, pieces, geo).unwrap(),
            name: name.map(str::to_owned),
            paths: files
                .iter()
                .map(|(path, _, _)| (*path).to_owned())
                .collect(),
            info_hash: "ab".repeat(20),
            private: false,
            info_bytes: Vec::new(),
        }
    }

    fn listed(parsed: &ParsedTorrent) -> Vec<(u32, String, u64)> {
        torrent_files(parsed)
            .unwrap()
            .unwrap()
            .files
            .into_iter()
            .map(|file| (file.idx, file.path, file.size))
            .collect()
    }

    #[test]
    fn relative_paths_reject_traversal() {
        assert!(check_relative_path("movie.mkv").is_ok());
        assert!(check_relative_path("dir/sub/file.bin").is_ok());
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "./a",
            "a\\b",
            "a/",
        ] {
            assert!(
                check_relative_path(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn multi_file_torrents_keep_nested_dirs_under_the_container_and_skip_padding() {
        let torrent = parsed(
            Some("Album"),
            &[
                ("a.bin", 20, false),
                (".pad/12", 12, true),
                ("disc 2/sub/b.bin", 5, false),
            ],
        );
        assert_eq!(
            listed(&torrent),
            vec![
                (0, "Album/a.bin".to_owned(), 20),
                (2, "Album/disc 2/sub/b.bin".to_owned(), 5),
            ]
        );
    }

    #[test]
    fn single_file_torrents_register_the_bare_file_name() {
        // 单文件种子（真实文件只有一个，padding 不算）不加容器目录。
        let torrent = parsed(
            Some("movie.mkv"),
            &[("movie.mkv", 40, false), (".pad/8", 8, true)],
        );
        assert_eq!(listed(&torrent), vec![(0, "movie.mkv".to_owned(), 40)]);
    }

    #[test]
    fn a_nameless_multi_file_torrent_falls_back_to_the_info_hash() {
        let torrent = parsed(None, &[("a", 1, false), ("b", 2, false)]);
        let paths: Vec<String> = listed(&torrent)
            .into_iter()
            .map(|(_, path, _)| path)
            .collect();
        let hash = "ab".repeat(20);
        assert_eq!(paths, vec![format!("{hash}/a"), format!("{hash}/b")]);
    }

    #[test]
    fn unsafe_paths_or_names_reject_the_whole_torrent() {
        let traversal = parsed(
            Some("x"),
            &[("ok", 1, false), ("../../etc/passwd", 1, false)],
        );
        assert!(torrent_files(&traversal).is_err());
        let bad_name = parsed(Some(".."), &[("a", 1, false), ("b", 1, false)]);
        assert!(torrent_files(&bad_name).is_err());
        // 单文件种子不用种子名作目录，名字不参与校验；文件路径本身仍要安全。
        let single = parsed(Some("a\\b"), &[("c:\\x", 1, false)]);
        assert!(torrent_files(&single).is_err());
    }

    #[test]
    fn padding_only_torrents_have_nothing_to_register() {
        let torrent = parsed(Some("x"), &[(".pad/1", 16, true)]);
        assert!(torrent_files(&torrent).unwrap().is_none());
    }
}
