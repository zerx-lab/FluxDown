//! 输入框里的来源行：分类、去重、成功提交后的回收。
//!
//! 一行一个来源：`magnet:` 开头是磁力，`http://` / `https://` 开头是直链，其余（含空白夹带的
//! 多个链接、`ftp://` 等）无法识别，不提交。这里只做形状判断，链接是否真能离线下载由云端决定。

use std::collections::HashSet;

use fluxdown_protocol::OfflineSourceKind;

use crate::model::text::sanitize;

const MAGNET_PREFIX: &str = "magnet:";
const HTTP_PREFIX: &str = "http://";
const HTTPS_PREFIX: &str = "https://";
const BTIH_MARKER: &str = "xt=urn:btih:";

/// 一个可提交的来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkSource {
    pub(crate) kind: OfflineSourceKind,
    /// 去掉首尾空白后的原文。
    pub(crate) url: String,
    /// 去重键：同一来源的不同写法（域名大小写、磁力哈希大小写）相同。
    pub(crate) key: String,
}

/// 无法提交的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InvalidReason {
    /// 形状无法识别。
    Unrecognized,
    /// HLS / DASH 分段清单：云端取不到完整文件。
    Segmented,
}

/// 无法提交的一行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InvalidLine {
    /// 1 起算的行号（空行也计数，与输入框里看到的一致）。
    pub(crate) line: usize,
    pub(crate) text: String,
    pub(crate) reason: InvalidReason,
}

/// 输入框全文的分析结果。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct InputAnalysis {
    /// 去重后的有效来源，保持输入顺序。
    pub(crate) sources: Vec<LinkSource>,
    pub(crate) invalid: Vec<InvalidLine>,
    /// 被去重丢掉的重复行数。
    pub(crate) duplicates: usize,
}

fn has_prefix(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn clean(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// 直链的主机名(小写,去掉账号密码、端口与 `www.` 前缀),用于在任务行里标明来源站点。
/// 不是 http(s) 链接或主机为空返回 `None`。
pub(crate) fn url_host(url: &str) -> Option<String> {
    let url = clean(url);
    let rest = [HTTPS_PREFIX, HTTP_PREFIX]
        .into_iter()
        .find(|prefix| has_prefix(url, prefix))
        .and_then(|prefix| url.get(prefix.len()..))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    // 账号密码里可能含 `@`,以最后一个为界。
    let host_port = authority.rsplit('@').next()?;
    let host = if host_port.starts_with('[') {
        host_port.split_inclusive(']').next()?
    } else {
        host_port.split(':').next()?
    };
    let host = sanitize(host.trim_end_matches('.'))
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    let host = match host.strip_prefix("www.") {
        Some(rest) if !rest.is_empty() => rest.to_owned(),
        _ => host,
    };
    (!host.is_empty()).then_some(host)
}

/// 直链路径（忽略查询串与片段，大小写不敏感）是 HLS / DASH 分段清单（`.m3u8` / `.m3u` /
/// `.mpd`）：云端取不到完整文件，离线下载不支持。不是 http(s) 链接返回 `false`。
pub(crate) fn is_segmented_manifest(url: &str) -> bool {
    const SUFFIXES: [&str; 3] = [".m3u8", ".m3u", ".mpd"];
    let url = clean(url);
    let Some(rest) = [HTTPS_PREFIX, HTTP_PREFIX]
        .into_iter()
        .find(|prefix| has_prefix(url, prefix))
        .and_then(|prefix| url.get(prefix.len()..))
    else {
        return false;
    };
    // 主机之后第一个 `/` `?` `#` 起是路径 + 查询 + 片段；`?` / `#` 排在前面说明没有路径。
    let Some(tail) = rest.find(['/', '?', '#']).and_then(|at| rest.get(at..)) else {
        return false;
    };
    let path = tail.split(['?', '#']).next().unwrap_or_default().as_bytes();
    SUFFIXES.iter().any(|suffix| {
        path.len()
            .checked_sub(suffix.len())
            .and_then(|start| path.get(start..))
            .is_some_and(|end| end.eq_ignore_ascii_case(suffix.as_bytes()))
    })
}

/// 一行（已 trim）的来源种类；无法识别返回 `None`。
pub(crate) fn classify(line: &str) -> Option<OfflineSourceKind> {
    let line = clean(line);
    if line.is_empty() || line.chars().any(char::is_whitespace) {
        return None;
    }
    if has_prefix(line, MAGNET_PREFIX) {
        return (line.len() > MAGNET_PREFIX.len()).then_some(OfflineSourceKind::Magnet);
    }
    let rest = if has_prefix(line, HTTPS_PREFIX) {
        line.get(HTTPS_PREFIX.len()..)
    } else if has_prefix(line, HTTP_PREFIX) {
        line.get(HTTP_PREFIX.len()..)
    } else {
        None
    };
    let rest = rest?;
    // 主机部分不能为空（`http:///x`、`https://?a=1`）。
    let host_empty = rest
        .chars()
        .next()
        .is_none_or(|c| matches!(c, '/' | '?' | '#'));
    (!host_empty).then_some(OfflineSourceKind::Http)
}

/// 去重键。磁力按 infohash（大小写不敏感）；直链的协议与主机大小写不敏感，路径与查询原样。
fn dedup_key(kind: OfflineSourceKind, line: &str) -> String {
    match kind {
        OfflineSourceKind::Magnet => {
            let lower = line.to_ascii_lowercase();
            match lower.find(BTIH_MARKER) {
                Some(at) => {
                    let start = at + BTIH_MARKER.len();
                    let hash = lower
                        .get(start..)
                        .and_then(|rest| rest.split('&').next())
                        .unwrap_or_default();
                    format!("magnet:{hash}")
                }
                None => lower,
            }
        }
        _ => {
            let Some(scheme_end) = line.find("://") else {
                return line.to_owned();
            };
            let host_start = scheme_end + 3;
            let (head, tail) = line
                .get(host_start..)
                .and_then(|rest| rest.find(['/', '?', '#']))
                .and_then(|at| line.split_at_checked(host_start + at))
                .unwrap_or((line, ""));
            let mut key = head.to_ascii_lowercase();
            key.push_str(tail);
            key
        }
    }
}

/// 分析输入框全文：空行忽略，无法识别的行记下行号，有效来源去重。
pub(crate) fn analyze(text: &str) -> InputAnalysis {
    let mut analysis = InputAnalysis::default();
    let mut seen = HashSet::new();
    for (index, raw) in text.lines().enumerate() {
        let line = clean(raw);
        if line.is_empty() {
            continue;
        }
        let Some(kind) = classify(line) else {
            analysis.invalid.push(InvalidLine {
                line: index + 1,
                text: line.to_owned(),
                reason: InvalidReason::Unrecognized,
            });
            continue;
        };
        if is_segmented_manifest(line) {
            analysis.invalid.push(InvalidLine {
                line: index + 1,
                text: line.to_owned(),
                reason: InvalidReason::Segmented,
            });
            continue;
        }
        let key = dedup_key(kind, line);
        if !seen.insert(key.clone()) {
            analysis.duplicates += 1;
            continue;
        }
        analysis.sources.push(LinkSource {
            kind,
            url: line.to_owned(),
            key,
        });
    }
    analysis
}

/// 删掉输入框里已成功提交的行（含它们的重复写法）；其余行（失败的、无法识别的）原样保留。
/// 首尾遗留的空行一并清掉。
pub(crate) fn remove_lines(text: &str, done: &HashSet<String>) -> String {
    let kept: Vec<&str> = text
        .lines()
        .filter(|raw| {
            let line = clean(raw);
            classify(line).is_none_or(|kind| !done.contains(&dedup_key(kind, line)))
        })
        .collect();
    let start = kept
        .iter()
        .position(|line| !clean(line).is_empty())
        .unwrap_or(kept.len());
    let end = kept
        .iter()
        .rposition(|line| !clean(line).is_empty())
        .map_or(start, |at| at + 1);
    kept[start..end].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_host_strips_credentials_port_and_www() {
        assert_eq!(
            url_host("https://user:p@ss@WWW.Example.com:8443/a.zip?x=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            url_host(" http://[::1]:8080/file").as_deref(),
            Some("[::1]")
        );
        assert_eq!(
            url_host("https://github.com#frag").as_deref(),
            Some("github.com")
        );
        assert_eq!(url_host("https://www./x").as_deref(), Some("www"));
        assert_eq!(url_host("https:///path"), None);
        assert_eq!(url_host("magnet:?xt=urn:btih:abc"), None);
        assert_eq!(url_host("ftp://example.com/a"), None);
        assert_eq!(url_host(""), None);
        assert_eq!(
            url_host("https://evil\u{202e}gpj.com/x").as_deref(),
            Some("evilgpj.com")
        );
    }

    #[test]
    fn classifies_by_scheme_case_insensitively() {
        assert_eq!(
            classify("https://example.com/a.zip"),
            Some(OfflineSourceKind::Http)
        );
        assert_eq!(
            classify("HTTP://EXAMPLE.com"),
            Some(OfflineSourceKind::Http)
        );
        assert_eq!(
            classify("magnet:?xt=urn:btih:ABC"),
            Some(OfflineSourceKind::Magnet)
        );
        assert_eq!(
            classify("  MAGNET:?xt=urn:btih:abc  "),
            Some(OfflineSourceKind::Magnet)
        );
    }

    #[test]
    fn rejects_everything_else() {
        for line in [
            "",
            "   ",
            "ftp://example.com/a",
            "example.com/a.zip",
            "http://",
            "https:///path",
            "https://?q=1",
            "magnet:",
            "https://a.com/x https://b.com/y",
            "magnet:?xt=urn:btih:abc other",
            "ed2k://|file|a|1|h|/",
            "اختبار",
            "👍🏽",
            "http:/example.com",
        ] {
            assert_eq!(classify(line), None, "{line:?}");
        }
    }

    #[test]
    fn multibyte_text_shorter_than_a_prefix_is_not_a_panic() {
        assert_eq!(classify("磁"), None);
        assert_eq!(classify("磁力链接磁力链接"), None);
    }

    #[test]
    fn bom_and_crlf_are_tolerated() {
        let analysis = analyze("\u{feff}https://a.com/x\r\nmagnet:?xt=urn:btih:abc\r\n");
        assert_eq!(analysis.sources.len(), 2);
        assert!(analysis.invalid.is_empty());
        assert_eq!(analysis.sources[0].url, "https://a.com/x");
    }

    #[test]
    fn analyze_numbers_lines_from_one_and_counts_blanks() {
        let analysis = analyze("https://a.com/x\n\nnot a link\n\nhttps://b.com/y\nftp://c");
        assert_eq!(analysis.sources.len(), 2);
        assert_eq!(
            analysis.invalid,
            vec![
                InvalidLine {
                    line: 3,
                    text: "not a link".to_owned(),
                    reason: InvalidReason::Unrecognized,
                },
                InvalidLine {
                    line: 6,
                    text: "ftp://c".to_owned(),
                    reason: InvalidReason::Unrecognized,
                },
            ]
        );
    }

    #[test]
    fn segmented_manifest_is_decided_by_the_path_suffix_only() {
        for url in [
            "https://v.example.com/live/index.m3u8",
            "http://v.example.com/a/b.M3U8",
            "https://v.example.com/a/list.m3u",
            "https://v.example.com/a/manifest.MPD",
            "https://v.example.com/a.m3u8?token=abc&exp=1",
            "https://v.example.com/a.mpd#t=10",
            "https://v.example.com/a.m3u8?x=1#frag.mp4",
            "  https://v.example.com/a.m3u8  ",
        ] {
            assert!(is_segmented_manifest(url), "{url}");
        }
        for url in [
            "https://v.example.com/a.mp4",
            "https://v.example.com/a.m3u8.zip",
            "https://v.example.com/m3u8",
            "https://v.example.com/a.mpd5",
            // 后缀只出现在查询串 / 片段里不算。
            "https://v.example.com/a.mp4?file=b.m3u8",
            "https://v.example.com/a.mp4#b.mpd",
            // 没有路径：后缀属于主机名或查询串。
            "https://stream.m3u8",
            "https://v.example.com?x=/a.m3u8",
            "https://v.example.com#/a.m3u8",
            // 不是 http(s)。
            "magnet:?xt=urn:btih:abc&dn=a.m3u8",
            "ftp://v.example.com/a.m3u8",
            "",
        ] {
            assert!(!is_segmented_manifest(url), "{url}");
        }
    }

    #[test]
    fn segmented_manifest_survives_very_long_queries_and_multibyte_paths() {
        let long = format!("https://v.example.com/a.m3u8?{}", "q=é&".repeat(50_000));
        assert!(is_segmented_manifest(&long));
        let long_path = format!("https://v.example.com/{}.mp4", "视频/".repeat(10_000));
        assert!(!is_segmented_manifest(&long_path));
        assert!(is_segmented_manifest(
            "https://v.example.com/视频/列表.m3u8"
        ));
    }

    #[test]
    fn segmented_manifests_are_reported_not_submitted() {
        let analysis = analyze("https://a.com/live.M3U8?t=1\nhttps://a.com/x.zip\nftp://c");
        assert_eq!(analysis.sources.len(), 1);
        assert_eq!(analysis.sources[0].url, "https://a.com/x.zip");
        assert_eq!(
            analysis
                .invalid
                .iter()
                .map(|line| (line.line, line.reason))
                .collect::<Vec<_>>(),
            [
                (1, InvalidReason::Segmented),
                (3, InvalidReason::Unrecognized)
            ]
        );
    }

    #[test]
    fn duplicates_collapse_across_spellings() {
        let analysis = analyze(
            "https://Example.COM/Path?q=1\nhttps://example.com/Path?q=1\n\
             https://example.com/path?q=1\n\
             magnet:?xt=urn:btih:ABCDEF&dn=a\nmagnet:?dn=b&xt=urn:btih:abcdef\n",
        );
        // 路径大小写不同视为不同来源；主机大小写与磁力哈希大小写相同。
        assert_eq!(analysis.sources.len(), 3);
        assert_eq!(analysis.duplicates, 2);
        assert_eq!(analysis.sources[0].url, "https://Example.COM/Path?q=1");
    }

    #[test]
    fn empty_input_is_empty_analysis() {
        assert_eq!(analyze(""), InputAnalysis::default());
        assert_eq!(analyze("\n  \n\t\n"), InputAnalysis::default());
    }

    #[test]
    fn remove_lines_drops_done_sources_and_keeps_the_rest() {
        let analysis = analyze("https://a.com/x\nhttps://b.com/y\nnot a link\nhttps://A.com/x");
        let done: HashSet<String> = [analysis.sources[0].key.clone()].into();
        let left = remove_lines(
            "https://a.com/x\nhttps://b.com/y\nnot a link\nhttps://A.com/x",
            &done,
        );
        assert_eq!(left, "https://b.com/y\nnot a link");
    }

    #[test]
    fn remove_lines_trims_leftover_blank_edges() {
        let analysis = analyze("https://a.com/x");
        let done: HashSet<String> = [analysis.sources[0].key.clone()].into();
        assert_eq!(remove_lines("\nhttps://a.com/x\n\n", &done), "");
        assert_eq!(remove_lines("", &done), "");
        let none = HashSet::new();
        assert_eq!(remove_lines("a\n\nb", &none), "a\n\nb");
    }

    #[test]
    fn long_garbage_line_is_one_invalid_line() {
        let text = "x".repeat(100_000);
        let analysis = analyze(&text);
        assert_eq!(analysis.invalid.len(), 1);
        assert!(analysis.sources.is_empty());
    }
}
