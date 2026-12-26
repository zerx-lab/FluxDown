//! 磁力链接与种子元数据解析。

use super::TorrentSource;
use super::hex_val;
use super::normalize_bt_xt;
use crate::bt_types::BtHandle;
use std::borrow::Cow;
use std::time::Duration;

/// Extract the `dn=` (display name) parameter from a magnet URI, if present.
///
/// The decoded value is sanitized via `crate::naming::sanitize_filename`
/// to strip path separators and other illegal characters (`/`, `\`, `:`, …),
/// matching `meta_prober::extract_dn_from_magnet`.  Without this, an illegal
/// `dn=` would flow into the DB display name and the metadata-failure fallback
/// file name inconsistently with the queued-task path.  Returns `None` when the
/// decoded value is empty (before sanitization), so callers fall back to a
/// generated name instead of the literal `"download"` placeholder.
pub(crate) fn magnet_display_name(url: &str) -> Option<String> {
    url.split('&')
        .find_map(|part| {
            let part = part.strip_prefix("magnet:?").unwrap_or(part);
            part.strip_prefix("dn=")
        })
        .and_then(|raw| {
            let decoded = urlencoding_decode(raw);
            if decoded.is_empty() {
                None
            } else {
                Some(crate::naming::sanitize_filename(&decoded))
            }
        })
}

/// Minimal percent-decoding for `dn=` values (UTF-8 safe).
///
/// Collects **both** percent-encoded bytes (`%XX`) **and** literal bytes into a
/// shared byte buffer, then decodes the buffer as UTF-8 (with GBK fallback).
/// This correctly handles multi-byte characters (e.g. CJK, emoji) regardless of
/// whether they arrive percent-encoded or as raw literal UTF-8 — many BT
/// clients write the original UTF-8 directly into `dn=` (e.g. `dn=中文电影`).
/// Decoding per-byte via `b as char` would treat each UTF-8 byte as a Latin-1
/// code point and produce mojibake.
///
/// `+` decodes to a space (flushing the accumulated buffer first, since it is a
/// genuine delimiter).  Incomplete or invalid `%` sequences are kept as literal
/// bytes rather than silently padded with zeros.
pub(super) fn urlencoding_decode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut bytes_buf: Vec<u8> = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // Flush accumulated percent-encoded bytes into `out`.
    // 优先 UTF-8，否则旧式字节打分解码（应对老旧中文资源库 magnet 中的 GBK 编码
    // dn=），恒成功。
    let flush = |buf: &mut Vec<u8>, out: &mut String| {
        if !buf.is_empty() {
            out.push_str(&crate::naming::decode_legacy_bytes(
                buf,
                crate::naming::NameHints::default(),
            ));
            buf.clear();
        }
    };

    while i < len {
        match bytes[i] {
            b'+' => {
                flush(&mut bytes_buf, &mut out);
                out.push(' ');
                i += 1;
            }
            b'%' if i + 2 < len => {
                // Full %XX sequence — decode as a byte only if both are
                // valid hex digits; otherwise treat `%` as a literal.
                let hi = bytes[i + 1];
                let lo = bytes[i + 2];
                if let (Some(h), Some(l)) = (hex_val(hi), hex_val(lo)) {
                    bytes_buf.push(h << 4 | l);
                    i += 3;
                } else {
                    // Not a valid `%XX` escape — keep the `%` as a literal byte
                    // (0x25, valid ASCII) in `bytes_buf` so it decodes together
                    // with any surrounding literal multi-byte sequence.
                    bytes_buf.push(b'%');
                    i += 1;
                }
            }
            b'%' => {
                // Incomplete `%` at end of string — treat the `%` and any
                // trailing bytes as literal content.  We push them as raw
                // bytes into `bytes_buf` (rather than `b as char`, which would
                // mangle multi-byte UTF-8 by re-interpreting each byte as a
                // Latin-1 code point) so the trailing sequence is decoded
                // together with surrounding literal bytes by
                // `decode_legacy_bytes`.  0x25 ('%') is valid ASCII and
                // safely passes through UTF-8 decoding unchanged.
                while i < len {
                    bytes_buf.push(bytes[i]);
                    i += 1;
                }
            }
            _ => {
                // Literal byte — accumulate into `bytes_buf` so that literal
                // multi-byte UTF-8 sequences (common in magnet `dn=` values,
                // e.g. `dn=中文电影`) are decoded as a whole instead of
                // per-byte via `b as char` (which produced mojibake).
                bytes_buf.push(bytes[i]);
                i += 1;
            }
        }
    }
    flush(&mut bytes_buf, &mut out);
    out
}

pub(super) const MAGNET_PREFIX: &str = "magnet:?";

/// 把磁力链接规范成 librqbit 能解析的形态。librqbit 的 `Magnet::parse` 对**每个** `xt`
/// 都要求精确前缀 `urn:btih:` / `urn:btmh:1220`（区分大小写），遇到任何其他 `xt`
/// 就整条拒绝（`expected xt to start with btih or btmh`），`add_torrent` 还要求小写
/// `magnet:` 开头。本函数：
///
/// - `MAGNET:?` 前缀统一为小写；
/// - `xt` 键大小写不敏感；`urn:btih:` / `urn:btmh:` 前缀统一为小写，32 位 base32
///   哈希转大写（librqbit 只认大写 base32；40 位 hex 两种大小写都认，保持原样）；
/// - 存在 BT `xt` 时丢弃其余 `xt`（`urn:ed2k:` / `urn:sha1:` / `urn:aich:` /
///   `urn:tree:tiger:` 等多协议磁力），以及 librqbit 不支持的非 `1220` multihash。
///
/// 没有任何 BT `xt`、或已是规范形态时原样返回（与规范化前行为完全一致）。只作用于
/// 交给 librqbit 的输入；DB 中的原始链接不改，复制链接 / URL 去重照旧。
pub(crate) fn normalize_magnet(url: &str) -> Cow<'_, str> {
    let Some(query) = url
        .get(..MAGNET_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(MAGNET_PREFIX))
        .and_then(|_| url.get(MAGNET_PREFIX.len()..))
    else {
        return Cow::Borrowed(url);
    };
    let mut changed = !url.starts_with(MAGNET_PREFIX);
    let mut has_bt = false;
    let mut parts: Vec<Cow<'_, str>> = Vec::new();
    for part in query.split('&') {
        let Some(value) = part
            .split_once('=')
            .filter(|(key, _)| key.eq_ignore_ascii_case("xt"))
            .map(|(_, value)| value)
        else {
            parts.push(Cow::Borrowed(part));
            continue;
        };
        match normalize_bt_xt(value) {
            Some(normalized) => {
                has_bt = true;
                if normalized == part {
                    parts.push(Cow::Borrowed(part));
                } else {
                    changed = true;
                    parts.push(Cow::Owned(normalized));
                }
            }
            None => changed = true,
        }
    }
    if !has_bt || !changed {
        return Cow::Borrowed(url);
    }
    Cow::Owned(format!("{MAGNET_PREFIX}{}", parts.join("&")))
}

/// Maximum time to wait for magnet metadata (DHT / peer) resolution before
/// failing the task (#379).
///
/// `session.add_torrent` for a magnet link blocks until metadata is fetched
/// from peers.  A dead magnet (no peers, DHT blocked by firewall/ISP, all
/// trackers unreachable) never resolves, which previously left the task in
/// "preparing" forever and the new-download dialog spinning on
/// "resolving magnet link" with no feedback or error.  Torrent-file tasks
/// are exempt — their metadata is local and `add_torrent` returns quickly.
pub(super) const MAGNET_METADATA_TIMEOUT: Duration = Duration::from_secs(300);

/// 已解析的元数据优先于磁力重拉，避免迁目录重跑再等 DHT。
pub(super) fn source_with_resolved_metadata(
    handle: &BtHandle,
    source: TorrentSource,
) -> TorrentSource {
    match handle.with_metadata(|meta| {
        if meta.torrent_bytes.is_empty() {
            None
        } else {
            Some(meta.torrent_bytes.to_vec())
        }
    }) {
        Ok(Some(bytes)) => TorrentSource::TorrentFileBytes(bytes),
        _ => source,
    }
}
