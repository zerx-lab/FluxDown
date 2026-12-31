//! 续种前补齐 BEP 52 分片层。
//!
//! v2 / 混合种子的逐片哈希在根级 `piece layers` 里，不属于 info：磁力元数据交换拿不到，用户给的
//! 种子文件也可能没带。缺了它，librqbit 把每一片都当成「没有」，文件完好也报
//! 「local data incomplete (0 / N bytes)」；续种以暂停态校验，又不会向对端要（#1527）。
//!
//! 缺的层先取会话缓存的种子，仍缺的按落盘文件算。两种来源都要对上 info 里的 `pieces root`
//! 才采用，因此损坏的文件算不出能用的层。

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use librqbit::ByteBufOwned;
use sha2::{Digest, Sha256};

/// v2 merkle 树的叶子大小。
const BLOCK_LEN: usize = 16 * 1024;
const LAYERS_KEY: &[u8] = b"piece layers";

type Hash = [u8; 32];

/// 种子缺少至少一个文件的分片层（v1 种子不需要）。
pub(super) fn is_missing(torrent: &[u8]) -> bool {
    librqbit::torrent_from_bytes(torrent)
        .ok()
        .and_then(|parsed| parsed.validate_with_known_piece_layers().ok())
        .is_some_and(|info| !info.has_all_piece_layers())
}

/// 给 `torrent` 补上能找到的分片层，其余字节不变；本来不缺或一层也没补到时返回 `None`。
///
/// `path_of` 按文件下标与种子内路径给出落盘位置，`None` 表示不算这个文件。会通读缺层的文件，
/// 须在阻塞线程上调用。
pub(super) fn fill(
    torrent: &[u8],
    cached: Option<&[u8]>,
    path_of: impl Fn(usize, PathBuf) -> Option<PathBuf>,
    is_cancelled: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    let parsed = librqbit::torrent_from_bytes(torrent).ok()?;
    let info = parsed.validate_with_known_piece_layers().ok()?;
    let missing: Vec<usize> = info.missing_piece_layers().collect();
    if missing.is_empty() {
        return None;
    }
    if let Some(layers) = cached
        .and_then(|bytes| librqbit::torrent_from_bytes(bytes).ok())
        .filter(|cached| cached.info.raw_bytes.as_ref() == parsed.info.raw_bytes.as_ref())
        .and_then(|cached| cached.piece_layers)
        && let Err(error) = info.load_piece_layers(&layers)
    {
        tracing::debug!(%error, "cached piece layers rejected");
    }

    let names: Vec<PathBuf> = info
        .iter_file_details()
        .map(|file| file.filename.to_pathbuf())
        .collect();
    let piece_len = info.lengths().default_piece_length();
    for position in missing.iter().copied() {
        // 内容相同的文件共用一层，前面补过就不再算。
        if info.piece_layer(position).is_some() {
            continue;
        }
        let Some(file) = info.v2_files().get(position) else {
            continue;
        };
        let Some(path) = names
            .get(file.file_index)
            .and_then(|name| path_of(file.file_index, name.clone()))
        else {
            continue;
        };
        let layer = match layer_of_file(&path, file.length, piece_len, &is_cancelled) {
            Ok(Some(layer)) => layer,
            Ok(None) if is_cancelled() => return None,
            Ok(None) => continue,
            Err(error) => {
                tracing::debug!(path = %path.display(), %error, "piece layer not computed");
                continue;
            }
        };
        let mut computed = info.known_piece_layers();
        computed.0 = vec![(
            ByteBufOwned::from(file.pieces_root.0.to_vec()),
            ByteBufOwned::from(layer),
        )];
        if let Err(error) = info.load_piece_layers(&computed) {
            tracing::debug!(path = %path.display(), %error, "file does not match the torrent");
        }
    }

    if missing
        .iter()
        .all(|position| info.piece_layer(*position).is_none())
    {
        return None;
    }
    let mut encoded = vec![b'd'];
    for (root, layer) in info.known_piece_layers().0 {
        push_string(&mut encoded, root.as_ref());
        push_string(&mut encoded, layer.as_ref());
    }
    encoded.push(b'e');
    with_layers(torrent, &encoded)
}

/// 一个文件的分片层（每片一个哈希，首尾相接）；长度不符或被取消时为 `None`。
fn layer_of_file(
    path: &Path,
    len: u64,
    piece_len: u32,
    is_cancelled: impl Fn() -> bool,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() != len {
        return Ok(None);
    }
    let leaves = usize::try_from(piece_len)
        .map_err(std::io::Error::other)?
        .div_ceil(BLOCK_LEN);
    let mut block = vec![0u8; BLOCK_LEN];
    let mut layer = Vec::new();
    let mut remaining = len;
    while remaining > 0 {
        if is_cancelled() {
            return Ok(None);
        }
        let mut hashes: Vec<Hash> = Vec::with_capacity(leaves);
        while hashes.len() < leaves && remaining > 0 {
            let want = usize::try_from(remaining).map_or(BLOCK_LEN, |left| left.min(BLOCK_LEN));
            let (chunk, _) = block.split_at_mut(want);
            file.read_exact(chunk)?;
            hashes.push(Sha256::digest(&*chunk).into());
            remaining -= want as u64;
        }
        // 末片不足的叶子按全零哈希补齐。
        hashes.resize(leaves, [0; 32]);
        layer.extend_from_slice(&merkle_root(hashes));
    }
    Ok(Some(layer))
}

/// 叶子数为 2 的幂的 merkle 根。
fn merkle_root(mut level: Vec<Hash>) -> Hash {
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| {
                let mut hasher = Sha256::new();
                pair.iter().for_each(|hash| hasher.update(hash));
                hasher.finalize().into()
            })
            .collect();
    }
    level.first().copied().unwrap_or_default()
}

fn push_string(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(value.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(value);
}

/// 换掉（或按键序插入）根字典里的 `piece layers`，其余条目逐字节保留。
fn with_layers(torrent: &[u8], layers: &[u8]) -> Option<Vec<u8>> {
    let mut rest = torrent.strip_prefix(b"d")?;
    let mut out = Vec::with_capacity(torrent.len() + layers.len() + LAYERS_KEY.len() + 3);
    out.push(b'd');
    let mut written = false;
    while rest.first() != Some(&b'e') {
        let (key, after_key) = take_string(rest)?;
        let (entry, after) = rest.split_at_checked(rest.len() - skip_value(after_key)?.len())?;
        if !written && key >= LAYERS_KEY {
            push_string(&mut out, LAYERS_KEY);
            out.extend_from_slice(layers);
            written = true;
        }
        if key != LAYERS_KEY {
            out.extend_from_slice(entry);
        }
        rest = after;
    }
    if !written {
        push_string(&mut out, LAYERS_KEY);
        out.extend_from_slice(layers);
    }
    out.push(b'e');
    Some(out)
}

fn take_string(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let colon = bytes.iter().position(|byte| *byte == b':')?;
    let (digits, rest) = bytes.split_at_checked(colon)?;
    let len = std::str::from_utf8(digits).ok()?.parse().ok()?;
    rest.get(1..)?.split_at_checked(len)
}

/// 跳过一个 bencode 值，返回其后的字节。
fn skip_value(mut bytes: &[u8]) -> Option<&[u8]> {
    let mut depth = 0usize;
    loop {
        match bytes.first()? {
            b'd' | b'l' => {
                depth += 1;
                bytes = bytes.get(1..)?;
            }
            b'e' => {
                depth = depth.checked_sub(1)?;
                bytes = bytes.get(1..)?;
            }
            b'i' => {
                let end = bytes.iter().position(|byte| *byte == b'e')?;
                bytes = bytes.get(end + 1..)?;
            }
            _ => bytes = take_string(bytes)?.1,
        }
        if depth == 0 {
            return Some(bytes);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use librqbit::{CreateTorrentOptions, TorrentVersion, create_torrent};

    /// 每片多个叶子、末片与末块都不满：按文件算出的层与制种时写下的一致；文件坏了则不采用。
    #[tokio::test]
    async fn computed_layers_match_the_original_torrent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let mut data: Vec<u8> = (0..5 * 64 * 1024 + 20_000u32)
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&path, &data).unwrap();
        for version in [TorrentVersion::V2, TorrentVersion::Hybrid] {
            let torrent = create_torrent(
                &path,
                CreateTorrentOptions {
                    piece_length: Some(64 * 1024),
                    version,
                    ..Default::default()
                },
                &librqbit::spawn_utils::BlockingSpawner::new(1),
            )
            .await
            .unwrap();
            let full = torrent.as_bytes().unwrap().to_vec();
            let stripped = {
                let parsed = librqbit::torrent_from_bytes(&full).unwrap();
                [b"d4:info", parsed.info.raw_bytes.as_ref(), b"e"].concat()
            };
            assert!(!is_missing(&full) && is_missing(&stripped));
            let landed = |_: usize, _: PathBuf| Some(path.clone());
            assert!(fill(&full, None, landed, || false).is_none());
            assert!(fill(&stripped, None, landed, || true).is_none());

            let from_file = fill(&stripped, None, landed, || false).unwrap();
            let from_cache = fill(&stripped, Some(&full), |_, _| None, || false).unwrap();
            assert_eq!(from_file, from_cache);
            let expected = librqbit::torrent_from_bytes(&full).unwrap();
            let filled = librqbit::torrent_from_bytes(&from_file).unwrap();
            assert_eq!(filled.info_hash, expected.info_hash);
            assert_eq!(filled.piece_layers, expected.piece_layers);

            data[70_000] ^= 1;
            std::fs::write(&path, &data).unwrap();
            assert!(fill(&stripped, None, landed, || false).is_none());
            data[70_000] ^= 1;
            std::fs::write(&path, &data).unwrap();
        }
    }

    #[test]
    fn layers_are_spliced_in_key_order_and_other_entries_kept() {
        for (torrent, expected) in [
            ("d4:infod1:ai1eee", "d4:infod1:ai1ee12:piece layersdee"),
            (
                "d8:announce1:x4:infod1:alee8:url-list1:ye",
                "d8:announce1:x4:infod1:alee12:piece layersde8:url-list1:ye",
            ),
            (
                "d4:infode12:piece layersd1:k1:ve8:url-list1:ye",
                "d4:infode12:piece layersde8:url-list1:ye",
            ),
        ] {
            let spliced = with_layers(torrent.as_bytes(), b"de").unwrap();
            assert_eq!(String::from_utf8(spliced).unwrap(), expected);
        }
        for broken in ["", "i1e", "d", "d4:info", "d4:infod", "d9:infodee"] {
            assert!(with_layers(broken.as_bytes(), b"de").is_none(), "{broken}");
        }
    }
}
