//! 油猴脚本接管端点的请求体解析（`/download`、`/download/batch`）。
//!
//! 端点语义：请求进入宿主的「外部下载」流程（桌面端弹快速下载确认框），
//! 与浏览器扩展 NMH 走完全相同的处理路径。

use serde::Deserialize;
use serde_json::Value;

use fluxdown_protocol::daemon::{CaptureRoutingHints, DownloadRequest};

/// 解析批量下载请求体。
///
/// 支持两种形态：
/// - `{ "urls": ["u1","u2"], "saveDir": "", "referrer": "", "cookies": "", "headers": {} }`
/// - `{ "items": [ { ...DownloadRequest }, ... ] }`（每项保留自己的文件名和请求上下文）
///
/// 只有旧的 `urls` 格式把共享字段附在换行连接的 URL 上，由捕获服务拆分。
pub(crate) fn parse_batch(body: &[u8]) -> Result<Vec<DownloadRequest>, String> {
    let mut v: Value = serde_json::from_slice(body).map_err(|e| format!("invalid JSON: {e}"))?;

    // 形态 A：urls 数组 + 共享字段
    if let Some(urls) = v.get("urls").and_then(|u| u.as_array()) {
        let joined = urls
            .iter()
            .filter_map(|u| u.as_str())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if joined.is_empty() {
            return Err("urls is empty".to_string());
        }
        v["url"] = Value::String(joined);
        let mut request: DownloadRequest = serde_json::from_value(v)
            .map_err(|error| format!("invalid shared download fields: {error}"))?;
        if !request.allows_url_split() {
            return Err(
                "shared URLs cannot carry a non-GET method, body or audio track".to_owned(),
            );
        }
        request.filename.clear();
        request.mime_type = None;
        request.routing_hints = request
            .routing_hints
            .filter(|hints| hints.context_unknown)
            .map(|_| CaptureRoutingHints {
                context_unknown: true,
                ..CaptureRoutingHints::default()
            });
        return Ok(vec![request]);
    }

    // 形态 B：items 数组（每项是一个 DownloadRequest）
    if let Some(items) = v.get("items").and_then(|i| i.as_array()) {
        let parsed: Vec<DownloadRequest> = items
            .iter()
            .map(DownloadRequest::deserialize)
            .collect::<Result<_, _>>()
            .map_err(|error| format!("invalid batch item: {error}"))?;
        if parsed.is_empty() {
            return Err("items is empty".to_string());
        }
        if parsed.iter().any(|request| {
            let url = request.url.trim();
            url.is_empty() || url.contains(['\r', '\n'])
        }) {
            return Err("each batch item must contain one URL".to_string());
        }
        return Ok(parsed);
    }

    Err("expected `urls` array or `items` array".to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_batch_urls_form_joins_and_carries_shared_fields() {
        let body = br#"{"urls":["https://a.com/1.zip","https://b.com/2.zip"],"saveDir":"D:/dl","referrer":"https://p.com/","cookies":"s=1"}"#;
        let requests = parse_batch(body).unwrap();
        let [dl] = requests.as_slice() else {
            panic!("legacy URLs share one context");
        };
        assert_eq!(dl.url, "https://a.com/1.zip\nhttps://b.com/2.zip");
        assert_eq!(dl.save_dir, "D:/dl");
        assert_eq!(dl.referrer, "https://p.com/");
        assert_eq!(dl.cookies, "s=1");
    }

    #[test]
    fn parse_batch_items_keep_names_directories_and_replay_context_separate() {
        let body = br#"{"items":[
            {"url":"https://a.test/file.zip","filename":"report.pdf","cookies":"sid=1",
             "headers":{"Authorization":"example"},"method":"POST","body":{"kind":"formData","fields":{"q":["one"]}}},
            {"url":"https://b.test/file.zip","filename":"archive.zip","saveDir":"D:/dl",
             "audioUrl":"https://b.test/audio","routingHints":{"contextUnknown":true}}
        ]}"#;
        let requests = parse_batch(body).unwrap();
        let [first, second] = requests.as_slice() else {
            panic!("expected two independent requests");
        };
        assert_eq!(first.filename, "report.pdf");
        assert_eq!(first.cookies, "sid=1");
        assert_eq!(first.headers.as_ref().unwrap()["Authorization"], "example");
        assert_eq!(first.method.as_deref(), Some("POST"));
        assert!(first.body.is_some());
        assert!(first.save_dir.is_empty());
        assert_eq!(second.filename, "archive.zip");
        assert_eq!(second.save_dir, "D:/dl");
        assert_eq!(second.audio_url.as_deref(), Some("https://b.test/audio"));
        assert!(second.routing_hints.unwrap().context_unknown);
        assert!(second.cookies.is_empty() && second.headers.is_none() && second.body.is_none());
    }

    #[test]
    fn parse_batch_rejects_items_that_cannot_preserve_replay_context() {
        let cases: &[&[u8]] = &[
            br#"{"urls":["https://a.com/1.zip"],"method":"POST"}"#,
            br#"{"items":[{"url":"https://a.com/1.zip\nhttps://b.com/2.zip","filename":"report.pdf"}]}"#,
            br#"{"items":[{"url":"https://a.com/1.zip"},{"url":" "}]}"#,
            br#"{"items":[{"url":"https://a.com/1.zip","headers":{"X-Test":2}}]}"#,
        ];
        for body in cases {
            assert!(parse_batch(body).is_err(), "expected error for {body:?}");
        }
    }

    #[test]
    fn parse_batch_rejects_invalid_input() {
        let cases: &[&[u8]] = &[br#"{"urls":[]}"#, br#"{}"#, b"not json"];
        for body in cases {
            assert!(parse_batch(body).is_err(), "expected error for {body:?}");
        }
    }
}
