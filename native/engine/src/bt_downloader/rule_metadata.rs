//! BT 规则只消费已校验的种子事实；磁力探测临时追加的 tracker 不进入任务种子。

use std::io::Write;
use std::path::Path;

use crate::bt_downloader::normalize_magnet;
use crate::bt_types::torrent_relative_path_is_safe;
use crate::model::BtFileEntry;
use url::Url;

pub(crate) struct Metadata {
    pub(crate) files: Vec<BtFileEntry>,
    pub(crate) private: bool,
    pub(crate) v1: Option<String>,
    pub(crate) v2: Option<String>,
}

// 逐个核对 xt，不能让后一项覆盖前面的冲突值。也不展开与身份无关的 so 范围。
fn verified_magnet(
    magnet: &str,
    torrent: &librqbit::TorrentMetaV1<librqbit::ByteBuf<'_>>,
) -> Result<Url, String> {
    let url = Url::parse(&normalize_magnet(magnet)).map_err(|_| "invalid magnet URL")?;
    if url.scheme() != "magnet" {
        return Err("expected a magnet URL".into());
    }
    let mut found = false;
    for (key, value) in url.query_pairs() {
        if key != "xt" {
            continue;
        }
        let matches = if let Some(hash) = value.strip_prefix("urn:btih:") {
            // 纯 v2 的 info_hash 是截断的 SHA-256，不是 btih。
            torrent.info.data.pieces.is_some()
                && hash.bytes().all(|b| b.is_ascii_alphanumeric())
                && hash.parse().ok() == Some(torrent.info_hash)
        } else if let Some(hash) = value.strip_prefix("urn:btmh:1220") {
            torrent.info_hash_v2.is_some()
                && hash.len() == 64
                && hash.parse().ok() == torrent.info_hash_v2
        } else {
            false
        };
        if !matches {
            return Err("magnet info hash does not match torrent".into());
        }
        found = true;
    }
    if !found {
        return Err("magnet has no BT info hash".into());
    }
    Ok(url)
}

/// 与手动添加同一口径：`:`、保留名和结尾的点只在 Windows 上不可用。
fn safe_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !(cfg!(windows) && name.ends_with(['.', ' ']))
        && !name.contains(['/', '\\'])
        && torrent_relative_path_is_safe(Path::new(name), cfg!(windows))
}

pub(crate) fn inspect(bytes: &[u8], magnet: Option<&str>) -> Result<Metadata, String> {
    inspect_inner(bytes, magnet, true)
}

/// Confirmed selections still require the same metadata and path checks, but
/// no longer need a second copy of every file name for the picker.
pub(crate) fn validate_magnet(bytes: &[u8], magnet: &str) -> Result<(), String> {
    inspect_inner(bytes, Some(magnet), false).map(|_| ())
}

fn inspect_inner(
    bytes: &[u8],
    magnet: Option<&str>,
    collect_files: bool,
) -> Result<Metadata, String> {
    let torrent = librqbit::torrent_from_bytes(bytes).map_err(|_| "invalid torrent metadata")?;
    if let Some(magnet) = magnet {
        verified_magnet(magnet, &torrent)?;
    }
    // BEP 9 只传 info，磁力的 v2 piece layers 由下载会话向对端获取。
    let info = torrent
        .info
        .data
        .validate()
        .map_err(|_| "invalid torrent info")?;
    if info.version().has_v2() {
        if let Some(layers) = &torrent.piece_layers {
            info.load_piece_layers(layers)
                .map_err(|_| "invalid torrent piece layers")?;
        }
        if magnet.is_none() {
            info.check_all_piece_layers()
                .map_err(|_| "missing torrent piece layers")?;
        }
    }
    if let Some(pieces) = &info.info().pieces
        && u64::from(info.lengths().total_pieces()) * 20 != pieces.as_ref().len() as u64
    {
        return Err("invalid torrent piece hash count".into());
    }
    if info.name().is_some_and(|name| !safe_component(&name)) {
        return Err("unsafe torrent name".into());
    }
    // 混合种子的文件迭代走 v1 列表，另查 v2 树中的链接标记。
    if info.info().file_tree.as_ref().is_some_and(|tree| {
        tree.files.iter().any(|file| {
            file.attr
                .as_ref()
                .is_some_and(|attr| attr.as_ref().contains(&b'l'))
        })
    }) {
        return Err("torrent symlinks are not supported".into());
    }
    let mut files = Vec::new();
    let mut has_files = false;
    let mut total = 0i64;
    for (index, file) in info.iter_file_details().enumerate() {
        let attrs = file.attrs();
        if attrs.symlink || file.symlink_path.is_some() {
            return Err("torrent symlinks are not supported".into());
        }
        let mut path = String::new();
        for part in file.filename.iter_components() {
            if !safe_component(&part) {
                return Err("unsafe torrent file path".into());
            }
            if collect_files && !attrs.padding {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(&part);
            }
        }
        if attrs.padding {
            continue;
        }
        let size = i64::try_from(file.len).map_err(|_| "torrent file too large")?;
        total = total
            .checked_add(size)
            .ok_or("torrent file size overflow")?;
        let index = i32::try_from(index).map_err(|_| "too many torrent files")?;
        has_files = true;
        if collect_files {
            files.push(BtFileEntry { index, path, size });
        }
    }
    if !has_files {
        return Err("torrent contains no downloadable files".into());
    }
    Ok(Metadata {
        files,
        private: info.info().private,
        v1: info
            .version()
            .has_v1()
            .then(|| torrent.info_hash.as_string()),
        v2: torrent.info_hash_v2.map(|hash| hash.as_string()),
    })
}

// 复用 fork 对 ws 的校验、去重和上限，但不能让 Magnet::parse 展开 so 范围。
fn magnet_web_seeds(url: &Url) -> Result<Vec<String>, String> {
    let mut seeds = url.query_pairs().filter(|(key, _)| key == "ws").peekable();
    if seeds.peek().is_none() {
        return Ok(Vec::new());
    }
    let prefix = "magnet:?";
    let mut source = url::form_urlencoded::Serializer::for_suffix(prefix.to_owned(), prefix.len());
    source.extend_pairs(url.query_pairs().filter(|(key, _)| key == "xt"));
    source.extend_pairs(seeds);
    librqbit::Magnet::parse(&source.finish())
        .map(|magnet| magnet.web_seeds)
        .map_err(|_| "invalid magnet web seeds".to_owned())
}

/// 分享已重建的磁力时，不能从探测缓存或无效的原始链接引入新出口。
pub(crate) fn append_magnet_web_seeds(output: &mut String, original: &str) {
    let Ok(url) = Url::parse(&normalize_magnet(original)) else {
        return;
    };
    if url.scheme() != "magnet" {
        return;
    }
    let Ok(seeds) = magnet_web_seeds(&url) else {
        return;
    };
    for seed in seeds {
        output.push_str("&ws=");
        output.extend(url::form_urlencoded::byte_serialize(seed.as_bytes()));
    }
}

/// 仅用于 list_only 的磁力结果。与 fork 一致，每个有效 tr 独占一层；
/// 保留原始 info 和已有的 piece layers，tracker 和 Web Seed 只取自原磁力。
pub(crate) fn restore_magnet(bytes: &[u8], magnet: &str) -> Result<Vec<u8>, String> {
    let torrent = librqbit::torrent_from_bytes(bytes).map_err(|_| "invalid torrent metadata")?;
    let url = verified_magnet(magnet, &torrent)?;
    let web_seeds = magnet_web_seeds(&url)?;
    let mut trackers = url
        .query_pairs()
        .filter(|(key, _)| key == "tr")
        .filter_map(|(_, tr)| Url::parse(&tr).ok());
    let info: &[u8] = torrent.info.raw_bytes.as_ref();
    let mut out = Vec::new();
    out.extend_from_slice(b"d8:announce");
    let first = trackers.next();
    let announce = first.as_ref().map_or("", Url::as_str);
    write!(out, "{}:{announce}", announce.len()).map_err(|e| e.to_string())?;
    out.extend_from_slice(b"13:announce-listl");
    for tracker in first.into_iter().chain(trackers) {
        write!(out, "l{}:{tracker}e", tracker.as_str().len()).map_err(|e| e.to_string())?;
    }
    out.extend_from_slice(b"e4:info");
    let payload_len = if torrent.piece_layers.is_some() {
        bytes.len()
    } else {
        info.len()
    };
    // fork 限制每个 ws 最多 4096 字节，字符串长度前缀最多占 5 字节。
    let seeds_len = if web_seeds.is_empty() {
        0
    } else {
        b"8:url-listle".len() + web_seeds.iter().map(|s| s.len() + 5).sum::<usize>()
    };
    out.reserve_exact(payload_len + seeds_len + 1);
    out.extend_from_slice(info);
    if let Some(layers) = torrent.piece_layers {
        out.extend_from_slice(b"12:piece layersd");
        for (root, layer) in layers.0 {
            for value in [root, layer] {
                let bytes: &[u8] = value.as_ref();
                write!(out, "{}:", bytes.len()).map_err(|e| e.to_string())?;
                out.extend_from_slice(bytes);
            }
        }
        out.push(b'e');
    }
    if !web_seeds.is_empty() {
        out.extend_from_slice(b"8:url-listl");
        for seed in web_seeds {
            write!(out, "{}:{seed}", seed.len()).map_err(|e| e.to_string())?;
        }
        out.push(b'e');
    }
    out.push(b'e');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use sha2::Sha256;

    const HYBRID: &[u8] =
        b"d9:file treed1:ad0:d6:lengthi1e11:pieces root32:0123456789abcdef0123456789abcdefeee\
        6:lengthi1e12:meta versioni2e4:name1:a12:piece lengthi16384e6:pieces20:01234567890123456789\
        7:privatei1e7:unknown3:rawe";

    fn envelope(info: &[u8]) -> Vec<u8> {
        [b"d8:announce13:https://extra4:info".as_slice(), info, b"e"].concat()
    }

    #[test]
    fn private_hybrid_matches_each_full_hash_including_v2_only_magnet() {
        let bytes = envelope(HYBRID);
        let v1 = hex::encode(Sha1::digest(HYBRID));
        let v2 = hex::encode(Sha256::digest(HYBRID));
        let magnet = format!("MAGNET:?XT=URN:BTMH:1220{v2}");
        let meta = inspect(&bytes, Some(&magnet)).unwrap();
        assert!(meta.private);
        assert_eq!(meta.v1.as_ref(), Some(&v1));
        assert_eq!(meta.v2.as_ref(), Some(&v2));
        assert_eq!(meta.files[0].path, "a");
        let both = format!("{magnet}&xt=urn:btih:{v1}");
        assert!(inspect(&bytes, Some(&both)).is_ok());
        let wrong = format!("{magnet}&xt=urn:btih:{}&xt=urn:btih:{v1}", "0".repeat(40));
        assert!(inspect(&bytes, Some(&wrong)).is_err());
        let wrong = format!("magnet:?xt=urn:btmh:1220{}{}", &v2[..40], "0".repeat(24));
        assert!(inspect(&bytes, Some(&wrong)).is_err());
        assert!(inspect(&bytes, Some("magnet:?dn=missing")).is_err());
    }

    #[test]
    fn pure_v2_does_not_expose_or_accept_a_truncated_btih() {
        let info =
            b"d9:file treed1:ad0:d6:lengthi1e11:pieces root32:0123456789abcdef0123456789abcdefeee\
            12:meta versioni2e4:name1:a12:piece lengthi16384ee";
        let bytes = envelope(info);
        let v2 = hex::encode(Sha256::digest(info));
        let meta = inspect(&bytes, Some(&format!("magnet:?xt=urn:btmh:1220{v2}"))).unwrap();
        assert!(meta.v1.is_none());
        assert_eq!(meta.v2.as_ref(), Some(&v2));
        let truncated = format!("magnet:?xt=urn:btih:{}", &v2[..40]);
        assert!(inspect(&bytes, Some(&truncated)).is_err());
    }

    #[test]
    fn restoring_trackers_preserves_raw_info_and_drops_probe_additions() {
        let bytes = envelope(HYBRID);
        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}",
            hex::encode(Sha256::digest(HYBRID))
        );
        let restored = restore_magnet(&bytes, &magnet).unwrap();
        let torrent = librqbit::torrent_from_bytes(&restored).unwrap();
        assert_eq!(torrent.info.raw_bytes.as_ref(), HYBRID);
        assert!(torrent.announce.unwrap().as_ref().is_empty());
        assert!(torrent.announce_list.is_empty());
        let magnet = format!("{magnet}&tr=https%3A%2F%2Fa%2Ft%3Fx%3D1%26y%3D2&tr=udp://b:80");
        let restored = restore_magnet(&bytes, &magnet).unwrap();
        let torrent = librqbit::torrent_from_bytes(&restored).unwrap();
        assert_eq!(torrent.info.raw_bytes.as_ref(), HYBRID);
        assert_eq!(torrent.announce.unwrap().as_ref(), b"https://a/t?x=1&y=2");
        assert_eq!(torrent.announce_list.len(), 2);
        assert_eq!(torrent.announce_list[0][0].as_ref(), b"https://a/t?x=1&y=2");
        assert_eq!(torrent.announce_list[1][0].as_ref(), b"udp://b:80");
    }

    #[test]
    fn restoring_magnet_keeps_complete_v2_layers_and_only_original_web_seeds() {
        let layer = [0xff; 64];
        let root = Sha256::digest(layer);
        let info = [
            b"d9:file treed1:ad0:d6:lengthi32768e11:pieces root32:".as_slice(),
            &root,
            b"eee12:meta versioni2e4:name1:a12:piece lengthi16384ee",
        ]
        .concat();
        let bytes = [
            b"d4:info".as_slice(),
            &info,
            b"12:piece layersd32:",
            &root,
            b"64:",
            &layer,
            b"e8:url-listl13:https://extraee",
        ]
        .concat();
        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}&tr=udp://b:80",
            hex::encode(Sha256::digest(&info))
        );
        let restored = restore_magnet(&bytes, &magnet).unwrap();
        let torrent = librqbit::torrent_from_bytes(&restored).unwrap();
        assert!(torrent.url_list.is_empty());
        let magnet = format!(
            "{magnet}&ws=https%3A%2F%2Fa%2Ft%3Fx%3D1%26y%3D2&ws=ftp://bad/\
             &ws=http://b/&ws=http://b/&ws=invalid"
        );
        let restored = restore_magnet(&bytes, &magnet).unwrap();
        let torrent = librqbit::torrent_from_bytes(&restored).unwrap();
        torrent.validate_with_piece_layers().unwrap();
        assert_eq!(torrent.info.raw_bytes.as_ref(), info.as_slice());
        assert_eq!(torrent.announce_list[0][0].as_ref(), b"udp://b:80");
        let expected = librqbit::Magnet::parse(&magnet).unwrap();
        assert_eq!(torrent.url_list, expected.web_seeds);
        assert_eq!(torrent.url_list, ["https://a/t?x=1&y=2", "http://b/"]);
        let layers = torrent.piece_layers.unwrap();
        assert_eq!(layers.0.len(), 1);
        assert_eq!(layers.0[0].0.as_ref(), &root[..]);
        assert_eq!(layers.0[0].1.as_ref(), &layer);
    }

    #[test]
    fn sharing_appends_only_valid_original_web_seeds_once_and_in_order() {
        let base = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";
        let original = format!(
            "{base}&dn=old&tr=https://old/&so=0-7&ws=ftp://bad/\
             &ws=https://a/t%3Fx%3D1%26y%3D%252B&ws=http://b/&ws=invalid\
             &ws=https%3A%2F%2Fa%2Ft%3Fx%3D1%26y%3D%252B"
        );
        let mut output = format!("{base}&dn=new&tr=https://kept/");
        append_magnet_web_seeds(&mut output, &original);
        assert_eq!(
            output,
            format!(
                "{base}&dn=new&tr=https://kept/&ws=https%3A%2F%2Fa%2Ft%3Fx%3D1%26y%3D%252B\
                 &ws=http%3A%2F%2Fb%2F"
            )
        );
    }

    #[test]
    fn sharing_does_not_import_web_seeds_from_other_sources() {
        let base = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";
        let mut output = base.to_owned();
        for original in [
            "https://host/?xt=urn:btih:0123456789012345678901234567890123456789&ws=https://a/",
            "magnet:?xt=urn:btih:bad&ws=https://a/",
            "magnet:?xt=urn:btih:0123456789012345678901234567890123456789&ws=ftp://bad/",
            base,
        ] {
            append_magnet_web_seeds(&mut output, original);
            assert_eq!(output, base);
        }
    }

    #[test]
    fn padding_does_not_renumber_files_or_make_an_empty_selection_valid() {
        let bytes = envelope(b"d5:filesld4:attr1:p6:lengthi3e4:pathl4:.pad1:3ee\
            d6:lengthi4e4:pathl3:dir1:beee4:name1:t12:piece lengthi16384e6:pieces20:01234567890123456789e");
        let meta = inspect(&bytes, None).unwrap();
        assert!(!meta.private);
        assert!(meta.v2.is_none());
        assert_eq!(meta.files.len(), 1);
        assert_eq!(meta.files[0].index, 1);
        assert_eq!(meta.files[0].path, "dir/b");
        assert_eq!(meta.files[0].size, 4);
        let padding = envelope(
            b"d4:attr1:p6:lengthi3e4:name1:p12:piece lengthi16384e6:pieces20:01234567890123456789e",
        );
        assert!(inspect(&padding, None).is_err());
    }

    #[test]
    fn names_reserved_by_windows_are_refused_only_there() {
        for name in ["Show: Part 1", "Agents.of.S.H.I.E.L.D.", "aux.c", "C:"] {
            let len = name.len();
            for info in [
                format!(
                    "d6:lengthi1e4:name{len}:{name}12:piece lengthi16384e6:pieces20:01234567890123456789e"
                ),
                format!(
                    "d5:filesld6:lengthi1e4:pathl{len}:{name}eee4:name1:t12:piece lengthi16384e6:pieces20:01234567890123456789e"
                ),
            ] {
                assert_eq!(
                    inspect(&envelope(info.as_bytes()), None).is_err(),
                    cfg!(windows),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn rejects_unsafe_components_and_links() {
        for (attr, path) in [
            ("", "2:.."),
            ("", "1:."),
            ("", "3:a/b"),
            ("", "0:"),
            ("4:attr1:l", "1:a"),
        ] {
            let info = format!(
                "d5:filesld{attr}6:lengthi1e4:pathl{path}1:beee4:name1:t12:piece lengthi16384e6:pieces20:01234567890123456789e"
            );
            assert!(
                inspect(&envelope(info.as_bytes()), None).is_err(),
                "{attr} {path}"
            );
        }
    }
}
