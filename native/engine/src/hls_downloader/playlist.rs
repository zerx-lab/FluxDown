//! 播放列表解析与画质选择。

use super::resume;
use super::segment::HlsRequestCtx;
use super::segment::RequestFailure;
use super::segment::audio_resume_key;
use super::segment::segment_items;
use crate::error::DownloadError;
use crate::intercept::ActivityNotes;
use crate::intercept::ctx::SegmentTrack;
use crate::intercept::ctx::SegmentsHeader;
use crate::intercept::ctx::TaskCtx;
use crate::intercept::drive::SegmentDecision;
use crate::intercept::drive::run_segments;
use crate::intercept::wants;
use crate::intercept_port::InterceptStage;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::model::HlsQualityOption;
use crate::output;
use crate::output::build_audio_path;
use crate::selection::SelectionOutcome;
use reqwest::Client;
use std::collections::HashMap;
use std::path::Path;

// ---------------------------------------------------------------------------
// HLS URL detection
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// HLS types
// ---------------------------------------------------------------------------

/// Parsed M3U8 content — either a master playlist or a media playlist.
pub enum M3u8Content {
    Master {
        variants: Vec<HlsVariant>,
    },
    Media {
        segments: Vec<HlsSegment>,
        total_duration: f32,
        media_sequence: u64,
        /// 播放列表中是否存在 EXT-X-MAP(fMP4/CMAF 初始化段)。`true` 时输出
        /// 是分片 MP4(ftyp+moov+[moof+mdat]*)而非 MPEG-TS,下游需相应改变
        /// 输出扩展名并跳过 TS→MP4 remux(#682)。
        has_map: bool,
        /// 播放列表是否为直播/未结束(无 EXT-X-ENDLIST 且非 VOD 类型)。
        live: bool,
        /// EXT-X-TARGETDURATION(秒),直播轮询间隔据此推算。
        target_duration: u64,
    },
}

/// A variant stream from a master playlist.
pub struct HlsVariant {
    pub bandwidth: u64,
    /// EXT-X-STREAM-INF 的 AVERAGE-BANDWIDTH(可选);只用作首段落盘前的总大小先验。
    pub average_bandwidth: Option<u64>,
    pub resolution: Option<(u64, u64)>,
    pub uri: String,
    /// 该变体的音频组(`AUDIO="group"`)指向独立 URI 的 EXT-X-MEDIA 音轨时
    /// 的绝对 URI;`None` 表示音频已内嵌在变体流里。
    pub audio_uri: Option<String>,
}

/// A single segment from a media playlist.
pub struct HlsSegment {
    pub uri: String,
    pub duration: f32,
    pub key: Option<HlsKey>,
    /// EXT-X-BYTERANGE 子区间 `(offset, length)`(字节)。`None` 表示整段就是
    /// 整个 `uri` 资源;`Some` 表示该段只是 `uri` 的一个子区间,下载时必须发
    /// `Range: bytes=offset-(offset+length-1)` 头并要求 206,否则多个段会各自
    /// 下载整文件、拼出 N 份完整副本(巨量损坏 + 撑爆磁盘)。
    pub byte_range: Option<(u64, u64)>,
    /// 本段生效的 EXT-X-BITRATE(kbps,粘性;带 BYTERANGE 的段不适用)。只用于进度估算。
    pub bitrate_kbps: Option<u64>,
    /// 本段是否紧跟 EXT-X-DISCONTINUITY(与前一段存在不连续点)。当前仅解析
    /// 并保留该标志;隐式 IV 仍按 RFC 8216 用绝对 Media Sequence Number 计算
    /// (见 `compute_default_iv` 注释),不连续点不重置该序号。
    pub discontinuity: bool,
    /// 本段生效的 EXT-X-MAP 初始化段(fMP4/CMAF)。RFC 8216 §4.3.2.4 规定该
    /// tag 粘性生效直到下一个 EXT-X-MAP 或播放列表结束,故同一 `HlsMap` 会
    /// 被多个连续段共享(#682)。`None` 表示 MPEG-TS 段,无需初始化段。
    pub map: Option<HlsMap>,
    /// 绝对 media sequence(播放列表 `MEDIA-SEQUENCE` + 位置);过滤分片后仍保持
    /// 原值,AES-128 隐式 IV 与直播游标都依赖它。
    pub sequence: u64,
    pub gap: bool,
    pub(super) timing: resume::SegmentTiming,
}

/// Encryption key info for a segment.
pub struct HlsKey {
    pub method: HlsKeyMethod,
    pub uri: String,
    pub iv: Option<String>,
}

/// Key encryption method.
#[derive(Clone, PartialEq, Eq)]
pub enum HlsKeyMethod {
    Aes128,
    None,
}

/// fMP4/CMAF 初始化段(EXT-X-MAP)。包含 `ftyp`+`moov` box,须在其粘性覆盖
/// 的首个媒体段之前写入输出文件一次;之后的媒体段只含 `moof`+`mdat`。
#[derive(Clone, PartialEq, Eq)]
pub struct HlsMap {
    pub uri: String,
    /// EXT-X-MAP 的 BYTERANGE 属性 `(offset, length)`。省略 offset 时视为 0
    /// ——不同于 EXT-X-BYTERANGE 段,init 段通常是独立小文件,标准未定义跨
    /// 多次出现的隐式偏移累计。`None` 表示整个 `uri` 资源就是初始化段。
    pub byte_range: Option<(u64, u64)>,
}

// ---------------------------------------------------------------------------
// URI resolution
// ---------------------------------------------------------------------------

/// Resolve a possibly-relative URI against a base URL.
/// If `uri` starts with `http://` or `https://`, return as-is.
/// Otherwise, strip the path component after the last `/` from `base_url`
/// and append `uri`.
/// Resolve a possibly-relative URI against a base URL using RFC 3986 rules.
pub(super) fn resolve_uri(base_url: &str, uri: &str) -> String {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }

    match url::Url::parse(base_url).and_then(|base| base.join(uri)) {
        Ok(resolved) => resolved.to_string(),
        // Fallback: simple concatenation
        Err(_) => match base_url.rsplit_once('/') {
            Some((parent, _)) => format!("{parent}/{uri}"),
            None => uri.to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// M3U8 parsing
// ---------------------------------------------------------------------------

/// Fetch and parse an M3U8 playlist from the given URL.
pub(super) async fn parse_m3u8(
    client: &Client,
    url: &str,
    ctx: &HlsRequestCtx<'_>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<FetchedPlaylist, RequestFailure> {
    Ok(ctx.fetch_small(client, url, cancel).await?.playlist()?)
}

/// 拉取到的播放列表:解析结果 + 原文(供插件 `manifestText` / 分片附加信息)。
pub(super) struct FetchedPlaylist {
    pub(super) content: M3u8Content,
    pub(super) raw: bytes::Bytes,
}

/// 去掉 UTF-8 BOM 与前导空白:m3u8_rs 要求首行就是 `#EXTM3U`,带 BOM 的
/// 合法播放列表否则会被误判为非播放列表。
pub(super) fn trim_playlist_prefix(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// 选出变体音频组里带独立 URI 的音轨(优先 DEFAULT=YES)。
pub(super) fn external_audio_uri(
    alternatives: &[m3u8_rs::AlternativeMedia],
    group: &str,
    base_url: &str,
) -> Option<String> {
    let mut candidates = alternatives.iter().filter(|a| {
        matches!(a.media_type, m3u8_rs::AlternativeMediaType::Audio)
            && a.group_id == group
            && a.uri.as_deref().is_some_and(|u| !u.is_empty())
    });
    let first = candidates.next()?;
    let chosen = if first.default {
        first
    } else {
        candidates.find(|a| a.default).unwrap_or(first)
    };
    chosen.uri.as_deref().map(|u| resolve_uri(base_url, u))
}

const NO_SEGMENTS: &str = "M3U8 media playlist has no segments";

/// 清单能解析但一个分片都没有：源站重启或停播后会短暂这样返回。
pub(super) fn has_no_segments(error: &DownloadError) -> bool {
    matches!(error, DownloadError::Other(message) if message == NO_SEGMENTS)
}

/// Parse already-fetched M3U8 bytes against a resolved base URL.
///
/// Split out from [`parse_m3u8`] purely for unit-testability: the HTTP fetch
/// above needs a live server/mock to exercise, but the playlist-parsing logic
/// (segment/key/map resolution, byte-range accounting) is pure and worth
/// testing directly (see `mod tests`).
pub(super) fn parse_m3u8_bytes(base_url: &str, bytes: &[u8]) -> Result<M3u8Content, DownloadError> {
    let bytes = trim_playlist_prefix(bytes);
    // 解析失败（含非法内容、缺 #EXTM3U 头）一律归为 NotAnHlsPlaylist——而
    // 非泛化的 Other——使调用方（`run_hls_download`）能与"内容合法但下游
    // 步骤失败"的真实 HLS 错误区分开，把误判为 HLS 的普通文件退回普通 HTTP
    // 下载器，而不是当作终态失败上报。
    let (_remaining, playlist) = m3u8_rs::parse_playlist(bytes)
        .map_err(|e| DownloadError::NotAnHlsPlaylist(format!("M3U8 parse error: {}", e)))?;

    match playlist {
        m3u8_rs::Playlist::MasterPlaylist(master) => {
            // I-frame 变体(EXT-X-I-FRAME-STREAM-INF)只含关键帧,是快进预览流,
            // 不能当画质选项,更不能参与"最高码率"自动选择。
            let variants: Vec<HlsVariant> = master
                .variants
                .iter()
                .filter(|v| !v.is_i_frame)
                .map(|v| {
                    let resolution = v.resolution.as_ref().map(|r| (r.width, r.height));
                    HlsVariant {
                        bandwidth: v.bandwidth,
                        average_bandwidth: v.average_bandwidth,
                        resolution,
                        uri: resolve_uri(base_url, &v.uri),
                        audio_uri: v
                            .audio
                            .as_deref()
                            .and_then(|g| external_audio_uri(&master.alternatives, g, base_url)),
                    }
                })
                .collect();

            if variants.is_empty() {
                return Err(DownloadError::Other(
                    "M3U8 master playlist has no variants".to_string(),
                ));
            }

            Ok(M3u8Content::Master { variants })
        }
        m3u8_rs::Playlist::MediaPlaylist(media) => {
            let media_sequence = media.media_sequence;
            let mut explicit_sequence = false;
            let mut partial = false;
            for line in bytes.split(|&b| b == b'\n').map(<[u8]>::trim_ascii) {
                if let Some(raw) = line.strip_prefix(b"#EXT-X-MEDIA-SEQUENCE:") {
                    if explicit_sequence
                        || std::str::from_utf8(raw)
                            .ok()
                            .and_then(|s| s.parse::<u64>().ok())
                            != Some(media_sequence)
                    {
                        return Err(DownloadError::Other("Invalid HLS media sequence".into()));
                    }
                    explicit_sequence = true;
                }
                if line.starts_with(b"#EXT-X-SKIP:") {
                    return Err(DownloadError::Other(
                        "HLS delta playlist requires a full snapshot".into(),
                    ));
                }
                partial |=
                    line.starts_with(b"#EXT-X-PART:") || line.starts_with(b"#EXT-X-PRELOAD-HINT:");
            }
            media_sequence
                .checked_add(media.segments.len() as u64)
                .ok_or_else(|| DownloadError::Other("HLS media sequence overflow".into()))?;
            let live = !media.end_list
                && !matches!(media.playlist_type, Some(m3u8_rs::MediaPlaylistType::Vod));
            let mut total_duration: f32 = 0.0;
            let mut start = 0.0;
            let mut program_date_time = None;
            let mut discontinuity_sequence = media.discontinuity_sequence;
            let mut current_key: Option<HlsKey> = None;
            // EXT-X-MAP(fMP4/CMAF 初始化段,#682)按 RFC 8216 §4.3.2.4 对其后
            // 所有段粘性生效,直到下一个 EXT-X-MAP 或播放列表结束。m3u8_rs 的
            // 解析器只把 `map` 挂在"标签出现的那一段"上、逐段清空(其
            // parser.rs 里 `map = None` 与 `encryption_key = None` 同步发生),
            // 与 `key` 字段同样是非粘性的——因此这里手动维护 `current_map`
            // 跨段传播,与下方 `current_key` 的处理方式完全一致。
            //
            // 已知限制:若 EXT-X-MAP 之前出现过 EXT-X-KEY(RFC 8216 §4.3.2.4/
            // §4.3.2.5 规定此时 init 段也应使用该密钥解密),m3u8_rs 的 `Map`
            // 结构不携带密钥/IV 信息,本实现无法据此解密——init 段字节按原样
            // (未解密)写入输出。现实中的 fMP4/CMAF 分发绝大多数场景下 init
            // 段本身未加密(仅媒体段加密),此限制不影响这些场景。
            let mut current_map: Option<HlsMap> = None;
            let mut segments: Vec<HlsSegment> = Vec::with_capacity(media.segments.len());
            // EXT-X-BYTERANGE 省略 @offset 时,offset = 同一 uri 上一子区间结束
            // 位置+1(按出现顺序累计)。键为已解析的绝对段 URI,值为该 uri 上
            // "下一个隐式子区间的起始 offset"(即上一子区间的 offset+length)。
            let mut byterange_next_offset: HashMap<String, u64> = HashMap::new();
            // EXT-X-BITRATE(RFC 8216bis §4.4.4.8)粘性生效到下一条同名标签,只作用于
            // 不带 EXT-X-BYTERANGE 的段;仅用于进度估算。
            let mut current_bitrate: Option<u64> = None;

            for seg in &media.segments {
                total_duration += seg.duration;
                if let Some(kbps) = ext_x_bitrate(seg) {
                    current_bitrate = Some(kbps);
                }

                if let Some(m) = &seg.map {
                    let map_byte_range = m
                        .byte_range
                        .as_ref()
                        .map(|br| (br.offset.unwrap_or(0), br.length));
                    current_map = Some(HlsMap {
                        uri: resolve_uri(base_url, &m.uri),
                        byte_range: map_byte_range,
                    });
                }

                if let Some(key) = &seg.key {
                    current_key = match &key.method {
                        &m3u8_rs::KeyMethod::AES128 => {
                            let key_uri = match key.uri.as_ref() {
                                Some(u) if !u.is_empty() => resolve_uri(base_url, u),
                                _ => {
                                    return Err(DownloadError::Other(
                                        "AES-128 KEY tag missing URI".to_string(),
                                    ));
                                }
                            };
                            Some(HlsKey {
                                method: HlsKeyMethod::Aes128,
                                uri: key_uri,
                                iv: key.iv.clone(),
                            })
                        }
                        &m3u8_rs::KeyMethod::None => Some(HlsKey {
                            method: HlsKeyMethod::None,
                            uri: String::new(),
                            iv: None,
                        }),
                        other => {
                            return Err(DownloadError::Other(format!(
                                "unsupported HLS encryption method: {:?}",
                                other
                            )));
                        }
                    };
                }

                // `m3u8-rs` 解析 `#EXT-X-KEY:METHOD=NONE` 失败时,整条标签会被降级进
                // `unknown_tags`(`tag == "X-KEY"`),段上不再有 `key`。而本状态机里
                // `None` 表示"沿用上一段密钥",于是声明为明文的段会被上一段的 AES-128
                // 密钥解密,以 PKCS7 unpad 失败告终。这里把那条被丢掉的标签识别回来,
                // 显式结束加密状态。
                if seg.key.is_none() && has_dropped_ext_x_key_method_none(seg) {
                    current_key = Some(HlsKey {
                        method: HlsKeyMethod::None,
                        uri: String::new(),
                        iv: None,
                    });
                }

                let seg_key = current_key.as_ref().and_then(|k| {
                    if k.method == HlsKeyMethod::Aes128 {
                        Some(HlsKey {
                            method: HlsKeyMethod::Aes128,
                            uri: k.uri.clone(),
                            iv: k.iv.clone(),
                        })
                    } else {
                        None
                    }
                });

                let resolved_uri = resolve_uri(base_url, &seg.uri);

                // EXT-X-BYTERANGE 解析:同一 uri 的多个段共享底层大文件的不同
                // 子区间。@offset 缺省时按出现顺序在该 uri 上累计(上一子区间
                // 结束位置)。offset+length 可能溢出 u64 → checked_add 报错而非
                // 回绕(回绕会请求错误区间、拼出损坏数据)。
                let byte_range = match &seg.byte_range {
                    Some(br) => {
                        let offset = match br.offset {
                            Some(o) => o,
                            None => byterange_next_offset
                                .get(&resolved_uri)
                                .copied()
                                .unwrap_or(0),
                        };
                        let next = offset.checked_add(br.length).ok_or_else(|| {
                            DownloadError::Other(format!(
                                "EXT-X-BYTERANGE offset+length overflow (offset={}, length={})",
                                offset, br.length
                            ))
                        })?;
                        byterange_next_offset.insert(resolved_uri.clone(), next);
                        Some((offset, br.length))
                    }
                    None => None,
                };

                if seg.discontinuity {
                    discontinuity_sequence = discontinuity_sequence.saturating_add(1);
                }
                if let Some(time) = seg.program_date_time {
                    program_date_time =
                        Some((time.timestamp(), time.timestamp_subsec_nanos(), start));
                }
                segments.push(HlsSegment {
                    uri: resolved_uri,
                    duration: seg.duration,
                    key: seg_key,
                    byte_range,
                    bitrate_kbps: current_bitrate.filter(|_| byte_range.is_none()),
                    discontinuity: seg.discontinuity,
                    map: current_map.clone(),
                    sequence: media_sequence + segments.len() as u64,
                    gap: seg.unknown_tags.iter().any(|tag| tag.tag == "X-GAP"),
                    timing: resume::SegmentTiming {
                        start,
                        discontinuity_sequence,
                        program_date_time,
                    },
                });
                start += f64::from(seg.duration);
            }

            let empty_snapshot = live && partial || media.end_list && media.target_duration != 0;
            if segments.is_empty() && !empty_snapshot {
                return Err(DownloadError::Other(NO_SEGMENTS.to_string()));
            }

            let has_map = segments.iter().any(|s| s.map.is_some());

            Ok(M3u8Content::Media {
                segments,
                total_duration,
                media_sequence,
                has_map,
                live,
                target_duration: media.target_duration,
            })
        }
    }
}

/// `true` 若 `seg` 携带一条被降级进 `unknown_tags` 的 `#EXT-X-KEY:METHOD=NONE`。
///
/// `m3u8-rs` 解析 `METHOD=NONE` 失败后,`alt` 回溯把整条标签降级成
/// `ExtTag { tag: "X-KEY", rest }`,段上不再有 `key`;而 `None` 在本模块的粘性状态机里
/// 表示"沿用上一段密钥",明文段因此会被上一段的密钥解密。RFC 8216 §4.3.2.4 规定
/// `METHOD=NONE` 时其他属性 MUST NOT 出现,故该形态必不带 `IV` —— 正是解析失败的那一类。
///
/// 只按 RFC 8216 §4.2 的严格拼写比对属性项(属性名 `METHOD`、值 `NONE`、`=` 两侧无空白),
/// 不为任何非法拼写放宽。
pub(super) fn has_dropped_ext_x_key_method_none(seg: &m3u8_rs::MediaSegment) -> bool {
    seg.unknown_tags.iter().any(|tag| {
        tag.tag == "X-KEY"
            && tag
                .rest
                .as_deref()
                .is_some_and(|rest| rest.split(',').any(|attr| attr == "METHOD=NONE"))
    })
}

/// 段上的 `#EXT-X-BITRATE:<kbps>`(m3u8-rs 不认识,落在 `unknown_tags`);非法值忽略。
pub(super) fn ext_x_bitrate(seg: &m3u8_rs::MediaSegment) -> Option<u64> {
    seg.unknown_tags
        .iter()
        .rev()
        .find(|tag| tag.tag == "X-BITRATE")
        .and_then(|tag| tag.rest.as_deref())
        .and_then(|kbps| kbps.trim().parse().ok())
}

/// Parse an IV hex string (e.g. "0x1234abcd...") into 16 bytes.
pub(super) fn parse_iv_hex(iv_str: &str) -> Result<[u8; 16], DownloadError> {
    let hex = iv_str
        .strip_prefix("0x")
        .or_else(|| iv_str.strip_prefix("0X"))
        .unwrap_or(iv_str);

    // 须先确认全是 hex:from_str_radix 还接受前导 `+`,位数不足时也不报错。
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DownloadError::Other(format!(
            "IV hex string must be 32 hex chars, got {}: {}",
            hex.len(),
            iv_str
        )));
    }

    u128::from_str_radix(hex, 16)
        .map(u128::to_be_bytes)
        .map_err(|e| DownloadError::Other(format!("invalid IV hex: {}", e)))
}

/// 续传检查点里记录的所选变体标识。bandwidth+resolution+去 query 的 path:
/// 变体 URI 常带会过期的 CDN 签名 token,续传时不能按完整 URI 匹配。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VariantId {
    pub(super) bandwidth: u64,
    pub(super) resolution: Option<(u64, u64)>,
    pub(super) path: String,
}

/// 在重新解析出的变体列表里找回上次所选变体:先完全匹配,再按
/// (bandwidth, resolution) 唯一匹配,最后按 path 唯一匹配;均不成立返回 `None`。
pub(super) fn match_saved_variant(variants: &[HlsVariant], saved: &VariantId) -> Option<usize> {
    if let Some(i) = variants.iter().position(|v| VariantId::of(v) == *saved) {
        return Some(i);
    }
    let unique = |pred: &dyn Fn(&VariantId) -> bool| -> Option<usize> {
        let mut it = variants
            .iter()
            .enumerate()
            .filter(|(_, v)| pred(&VariantId::of(v)));
        let first = it.next()?.0;
        if it.next().is_some() {
            None
        } else {
            Some(first)
        }
    };
    unique(&|v| v.bandwidth == saved.bandwidth && v.resolution == saved.resolution)
        .or_else(|| unique(&|v| v.path == saved.path))
}

/// 检查点里的所选变体;旧格式(无第四段)返回 `None`。
pub(super) fn parse_checkpoint_variant(s: &str) -> Option<VariantId> {
    VariantId::decode(resume::checkpoint_tag(s)?)
}

/// Compute the default IV from media_sequence + segment_index.
/// IV = (media_sequence + segment_index) as 128-bit big-endian.
///
/// `sequence_number` 是该段的绝对 Media Sequence Number(RFC 8216 §5.2:无显式
/// IV 时以段的 Media Sequence Number 作 IV)。该序号在整个播放列表内单调递增,
/// **不**在 EXT-X-DISCONTINUITY 处重置——不连续点改变的是 Discontinuity
/// Sequence Number,而非 Media Sequence Number。因此跟踪到的 `discontinuity`
/// 标志不参与隐式 IV 计算;若在此处"重置"序号反而会让合规加密流解出乱码。
///
/// 用 `saturating_add` 而非 `+`:序号接近 `u64::MAX` 时无检查加法在 debug 下
/// panic、在 release 下回绕得到错误 IV;饱和到 `u64::MAX` 不 panic,且此规模
/// 的段索引在现实播放列表中不可能出现,饱和值不会影响真实解密。
pub(super) fn compute_default_iv(media_sequence: u64, segment_index: usize) -> [u8; 16] {
    let sequence_number = media_sequence.saturating_add(segment_index as u64);
    let mut iv = [0u8; 16];
    // Write as 128-bit big-endian: lower 8 bytes at offset 8
    iv[8..16].copy_from_slice(&sequence_number.to_be_bytes());
    iv
}

/// 根播放列表(用户提交的 URL)被 403 拒绝:HTTP/2 回退的唯一触发条件。分片 / 子列表的
/// 403 不触发(那时可能已写盘,且同一主机的 WAF 会先拦根列表)。
pub(super) fn root_playlist_forbidden(error: &DownloadError, root_url: &str) -> bool {
    matches!(error, DownloadError::Request(e)
        if e.status() == Some(reqwest::StatusCode::FORBIDDEN)
            && e.url().is_some_and(|url| url.as_str() == root_url))
}

// ---------------------------------------------------------------------------
// Variant selection
// ---------------------------------------------------------------------------

/// Timeout for waiting on user quality selection (seconds).
/// After this duration, the best quality is auto-selected.
pub(super) const QUALITY_SELECTION_TIMEOUT_SECS: u64 = 60;

pub(super) async fn select_variant(
    task_id: &str,
    variants: &[HlsVariant],
    selector: &dyn crate::selection::HostSelection,
    cancel_token: &tokio_util::sync::CancellationToken,
    unattended: bool,
) -> Result<usize, DownloadError> {
    let auto_select_best = || -> Result<usize, DownloadError> {
        let (best_idx, best) = variants
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| v.bandwidth)
            .ok_or_else(|| DownloadError::Other("no variants in master playlist".to_string()))?;
        log_info!(
            "[hls-download] task {} auto-selected variant: bandwidth={}, resolution={:?}",
            task_id,
            best.bandwidth,
            best.resolution
        );
        Ok(best_idx)
    };

    // Skip the selector entirely when there is only one variant — no point
    // asking — or when the task was created unattended (RSS / silent takeover):
    // popping a dialog nobody is around to answer just delays the download by
    // the selection timeout.
    if variants.len() <= 1 || unattended {
        log_info!(
            "[hls-download] task {} skipping quality dialog ({} variant(s), unattended={})",
            task_id,
            variants.len(),
            unattended
        );
        return auto_select_best();
    }

    let options: Vec<HlsQualityOption> = variants
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let (w, h) = v.resolution.unwrap_or((0, 0));
            HlsQualityOption {
                index: i as i32,
                bandwidth: v.bandwidth as i64,
                width: w as i64,
                height: h as i64,
            }
        })
        .collect();

    log_info!(
        "[hls-download] task {} requesting quality selection ({} variants) via HostSelection (timeout={}s)",
        task_id,
        variants.len(),
        QUALITY_SELECTION_TIMEOUT_SECS
    );

    let timeout_duration = std::time::Duration::from_secs(QUALITY_SELECTION_TIMEOUT_SECS);

    tokio::select! {
        _ = cancel_token.cancelled() => {
            Err(DownloadError::Cancelled)
        }
        outcome = selector.select_hls_quality(task_id, &options, timeout_duration) => {
            let idx = match &outcome {
                SelectionOutcome::UserChose(idx) => {
                    log_info!(
                        "[hls-download] task {} user selected variant {}",
                        task_id, idx
                    );
                    *idx
                }
                SelectionOutcome::TimedOutDefaulted(idx) => {
                    log_info!(
                        "[hls-download] task {} quality selection timed out ({}s), defaulting to variant {}",
                        task_id, QUALITY_SELECTION_TIMEOUT_SECS, idx
                    );
                    *idx
                }
                SelectionOutcome::NoSelectorConfigured(idx) => {
                    log_info!(
                        "[hls-download] task {} no selector configured, defaulting to variant {}",
                        task_id, idx
                    );
                    *idx
                }
            };
            let variant = variants.get(idx as usize).ok_or_else(|| {
                DownloadError::Other(format!(
                    "invalid HLS quality index: {} (have {} variants)",
                    idx,
                    variants.len()
                ))
            })?;
            log_info!(
                "[hls-download] task {} using variant: bandwidth={}, resolution={:?}",
                task_id, variant.bandwidth, variant.resolution
            );
            Ok(idx as usize)
        }
    }
}

pub(super) async fn retain_separate_audio(
    p: &DownloadParams,
    audio_temp: &Path,
    video: &Path,
    avoid: &std::collections::HashSet<String>,
    mux_error: DownloadError,
    clear_vod_checkpoint: bool,
) -> Result<(), DownloadError> {
    let desired = build_audio_path(video);
    let (Some(dir), Some(name)) = (
        desired.parent(),
        desired.file_name().and_then(|n| n.to_str()),
    ) else {
        return Err(DownloadError::Other(format!(
            "invalid audio output: {}",
            desired.display()
        )));
    };
    let audio =
        output::publish_numbered_audio(&p.db, &p.task_id, audio_temp, dir, name, avoid).await?;
    crate::category_route::record_audio_output(p, &audio).await?;
    if clear_vod_checkpoint
        && let Err(error) = p.db.delete_config(&audio_resume_key(&p.task_id)).await
    {
        crate::logger::report_warning("hls-download", "remove_audio_checkpoint", &error);
    }
    let message = format!(
        "音频轨与视频合并失败（{mux_error}），输出仅含视频；音频轨已保存为 {}",
        audio.display()
    );
    log_warn!("[hls-download] task {} {}", p.task_id, message);
    if let Err(error) =
        crate::task_activity::record(&p.db, p.sink.as_ref(), &p.task_id, "warning", message, None)
            .await
    {
        crate::logger::report_warning("task-activity", "persist audio mux warning", &error);
    }
    Ok(())
}

/// 点播轨道的插件分片过滤。返回保留的分片与"被丢弃分片序号"的指纹(没有丢弃时为空串)。
/// 未声明 `segments` 阶段时原样返回,不构建上下文。
#[allow(clippy::too_many_arguments)]
pub(super) async fn filter_vod_track(
    p: &DownloadParams,
    task: &TaskCtx,
    notes: &ActivityNotes,
    track: SegmentTrack,
    playlist_url: &str,
    raw: &[u8],
    segments: Vec<HlsSegment>,
    media_sequence: u64,
    target_duration: u64,
) -> Result<(Vec<HlsSegment>, String), DownloadError> {
    if !wants(p.interceptor.as_ref(), InterceptStage::Segments) {
        let mut segments = segments;
        segments.retain(|s| !s.gap);
        return Ok((segments, String::new()));
    }
    let items = segment_items(raw, &segments, 0..segments.len());
    let (manifest_text, manifest_text_omitted) = crate::intercept::ctx::manifest_text(raw);
    let header = SegmentsHeader {
        task,
        format: "hls",
        track,
        playlist_url: playlist_url.to_string(),
        manifest_text,
        manifest_text_omitted,
        media_sequence: Some(media_sequence),
        target_duration: Some(target_duration as f64),
        period_index: None,
        representation_id: None,
    };
    let decision = run_segments(
        p.interceptor.as_ref(),
        notes,
        &p.cancel_token,
        InterceptStage::Segments,
        &header,
        &items,
    )
    .await?;
    let SegmentDecision {
        dropped,
        mut rewrites,
    } = decision;
    // 改写只换分片下载地址(key / EXT-X-MAP 地址不动);改写值每次运行都可能不同
    // (逐片签名),因此不参与续传指纹,指纹只由被丢弃的序号决定。
    let fingerprint = if dropped.is_empty() {
        String::new()
    } else {
        let joined = dropped
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(joined.as_bytes()))
    };
    let kept = segments
        .into_iter()
        .filter(|s| !s.gap && !dropped.contains(&s.sequence))
        .map(|mut s| {
            if let Some(uri) = rewrites.remove(&s.sequence) {
                s.uri = uri;
            }
            s
        })
        .collect();
    Ok((kept, fingerprint))
}

/// 解析后的独立音轨播放列表(尚未分配 temp 路径)。
pub(super) struct AudioPlaylist {
    pub(super) uri: String,
    pub(super) segments: Vec<HlsSegment>,
    pub(super) media_sequence: u64,
    /// `Some(EXT-X-TARGETDURATION)` = 直播音轨。
    pub(super) live_target: Option<u64>,
    /// 播放列表原文。
    pub(super) raw: bytes::Bytes,
    pub(super) filter: String,
}

/// 把非 HLS 播放列表错误转为真实失败:已确认是 HLS 后不允许退回普通 HTTP 下载。
pub(super) fn reject_not_hls(e: DownloadError) -> DownloadError {
    match e {
        DownloadError::NotAnHlsPlaylist(msg) => {
            DownloadError::Other(format!("invalid HLS playlist: {msg}"))
        }
        other => other,
    }
}

impl VariantId {
    pub(super) fn of(v: &HlsVariant) -> Self {
        let path = match url::Url::parse(&v.uri) {
            Ok(u) => u.path().to_string(),
            Err(_) => v
                .uri
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .to_string(),
        };
        Self {
            bandwidth: v.bandwidth,
            resolution: v.resolution,
            path,
        }
    }

    /// `bandwidth|WxH(无分辨率为 -)|path`;path 放最后,`|` 在 URL path 里会被转义。
    pub(super) fn encode(&self) -> String {
        let res = match self.resolution {
            Some((w, h)) => format!("{w}x{h}"),
            None => "-".to_string(),
        };
        format!("{}|{}|{}", self.bandwidth, res, self.path)
    }

    pub(super) fn decode(s: &str) -> Option<Self> {
        let mut parts = s.splitn(3, '|');
        let bandwidth = parts.next()?.parse().ok()?;
        let res = parts.next()?;
        let resolution = if res == "-" {
            None
        } else {
            let (w, h) = res.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        };
        let path = parts.next()?.to_string();
        Some(Self {
            bandwidth,
            resolution,
            path,
        })
    }
}
