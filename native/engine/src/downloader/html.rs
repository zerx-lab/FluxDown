//! 误把网页当成文件的识别。

use crate::http_exchange::HtmlEvidence;
use crate::http_exchange::InspectedPrefix;
use crate::http_exchange::UNEXPECTED_HTML_PREFIX;
use crate::http_exchange::held_file_info;
use crate::http_exchange::html_disposition_evidence;
use crate::http_exchange::html_mime;
use crate::job::PreprobedInfo;
use crate::request_spec::RequestSpec;
use std::path::Path;
use tokio::fs::File;

/// 文件头魔数嗅探读取的字节数（tar 的 `ustar` 位于 257，OOXML/APK 条目名在前几 KB）。
pub(crate) const SNIFF_HEAD_BYTES: u64 = 4096;

pub(super) async fn read_file_head(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = File::open(path).await?;
    let mut head = Vec::new();
    file.take(limit).read_to_end(&mut head).await?;
    Ok(head)
}

pub(crate) fn inspected_file(
    url: &str,
    spec: &RequestSpec,
    mut resp: reqwest::Response,
    prefix: bytes::Bytes,
) -> PreprobedInfo {
    let info = held_file_info(url, spec, &resp);
    resp.extensions_mut().insert(InspectedPrefix(prefix));
    PreprobedInfo {
        info,
        adapted: None,
        held: Some(resp),
    }
}

// Keep the diagnostic prefix for localization, but only successful-response
// rejections (not 401/403 login pages) qualify for saving.
pub(crate) fn can_save_html_failure(message: &str) -> bool {
    message
        .strip_prefix(UNEXPECTED_HTML_PREFIX)
        .and_then(|details| details.split_once(") "))
        .is_some_and(|(_, reason)| {
            reason.starts_with("instead of the expected file")
                || reason.starts_with("for a non-HTML download")
        })
}

pub(crate) fn html_evidence(
    content_type: &str,
    response_name: &str,
    source: crate::naming::NameSource,
) -> Option<HtmlEvidence> {
    html_mime(content_type)
        .map(HtmlEvidence::Mime)
        .or_else(|| html_disposition_evidence(response_name, source))
}

/// 分片响应是否标成网页。有的站点把分片也标成网页，还要用 [`has_html_signature`] 核对正文。
pub(crate) fn declares_html(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| html_mime(value).is_some())
}

/// 期望的是大文件，收到的却只是一小段 JSON / XML：过期链接的错误正文，不能当成品保存。
pub(super) async fn is_error_body(
    path: &Path,
    name: &str,
    len: i64,
    expected: i64,
) -> std::io::Result<bool> {
    const MAX_ERROR_BODY: i64 = 64 * 1024;
    const MIN_EXPECTED: i64 = 1024 * 1024;
    if len > MAX_ERROR_BODY || expected < MIN_EXPECTED {
        return Ok(false);
    }
    let text = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["json", "xml", "txt", "svg", "csv", "log", "md"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        });
    if text {
        return Ok(false);
    }
    let head = read_file_head(path, SNIFF_HEAD_BYTES).await?;
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&head);
    let body = head.trim_ascii_start();
    Ok(body.starts_with(b"<?xml")
        || body
            .strip_prefix(b"{")
            .is_some_and(|rest| matches!(rest.trim_ascii_start().first(), Some(b'"' | b'}'))))
}

// Recognize common HTML starts in the bounded decoded prefix when MIME is not HTML.
pub(crate) fn has_html_signature(prefix: &[u8]) -> bool {
    let prefix = prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix);
    let mut prefix = prefix.trim_ascii_start();
    if let Some(declaration) = prefix.strip_prefix(b"<?xml")
        && declaration.first().is_some_and(u8::is_ascii_whitespace)
    {
        let Some(end) = declaration.windows(2).position(|window| window == b"?>") else {
            return false;
        };
        prefix = declaration[end + 2..].trim_ascii_start();
    }
    while let Some(comment) = prefix.strip_prefix(b"<!--") {
        let Some(end) = comment.windows(3).position(|window| window == b"-->") else {
            return false;
        };
        prefix = comment[end + 3..].trim_ascii_start();
    }
    [
        b"<!doctype html".as_slice(),
        b"<html",
        b"<head",
        b"<body",
        b"<title",
        b"<meta",
        b"<script",
        b"<style",
        b"<div",
        b"<p",
        b"<h1",
        b"<h2",
        b"<h3",
        b"<h4",
        b"<h5",
        b"<h6",
        b"<a",
        b"<table",
        b"<form",
        b"<center",
        b"<ul",
        b"<ol",
        b"<br",
        b"<span",
        b"<img",
        b"<section",
    ]
    .into_iter()
    .any(|tag| {
        prefix
            .get(..tag.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(tag))
            && prefix.get(tag.len()..).is_some_and(|rest| {
                rest.starts_with(b"/>")
                    || rest
                        .first()
                        .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
            })
    })
}

#[cfg(test)]
mod tests {
    use super::is_error_body;

    /// 过期链接用 200 返回的 JSON / XML 不能当成大文件保存；小文件和本来就是文本的照收。
    #[tokio::test]
    async fn an_error_body_is_not_the_expected_large_file() -> std::io::Result<()> {
        const GIB: i64 = 1 << 30;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("body");
        for (body, name, expected, is_error) in [
            (&b"{\"code\":403}"[..], "a.zip", GIB, true),
            (b"<?xml version=\"1.0\"?><Error/>", "a.mp4", GIB, true),
            (b"{\"code\":403}", "a.json", GIB, false),
            (b"{\"code\":403}", "a.zip", 4096, false),
            (b"PK\x03\x04", "a.zip", GIB, false),
        ] {
            std::fs::write(&path, body)?;
            let len = i64::try_from(body.len()).unwrap_or(i64::MAX);
            assert_eq!(
                is_error_body(&path, name, len, expected).await?,
                is_error,
                "{name} {expected}"
            );
        }
        Ok(())
    }
}
