//! 油猴脚本接管端点的请求体解析（`/download`、`/download/batch`）。
//!
//! 端点语义：请求进入宿主的「外部下载」流程（桌面端弹快速下载确认框），
//! 与浏览器扩展 NMH 走完全相同的处理路径。

use serde_json::Value;

use fluxdown_protocol::daemon::{CaptureRoutingHints, DownloadRequest};

/// 解析批量下载请求体。
///
/// 支持两种形态：
/// - `{ "urls": ["u1","u2"], "saveDir": "", "referrer": "", "cookies": "", "headers": {} }`
/// - `{ "items": [ { ...DownloadRequest }, ... ] }`：逐项保留下载上下文和顺序。
///
/// 只有旧版 `urls` 形态使用换行连接，由宿主拆分共享字段的请求。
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
        let headers = v
            .get("headers")
            .and_then(|h| h.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect::<HashMap<String, String>>()
            })
            .filter(|m| !m.is_empty());
        return Ok(vec![DownloadRequest {
            url: joined,
            filename: String::new(),
            name_hints: None,
            browser_source: None,
            save_dir: str_field(&v, "saveDir"),
            referrer: str_field(&v, "referrer"),
            cookies: str_field(&v, "cookies"),
            headers,
            file_size: v.get("fileSize").and_then(|f| f.as_i64()),
            mime_type: None,
            hls_hint: false,
            method: None,
            body: None,
            audio_url: None,
        }]);
    }

    if let Some(items) = v.get_mut("items").filter(|items| items.is_array()) {
        let mut parsed: Vec<DownloadRequest> = serde_json::from_value(items.take())
            .map_err(|e| format!("invalid download items: {e}"))?;
        if parsed.is_empty() {
            return Err("items is empty".to_string());
        }
        for (index, item) in parsed.iter_mut().enumerate() {
            let trimmed_start = item.url.trim_start();
            let start = item.url.len() - trimmed_start.len();
            let url = trimmed_start.trim_end();
            if url.is_empty() || url.contains(['\r', '\n']) {
                return Err(format!("item {} must contain one URL", index + 1));
            }
            item.url.truncate(start + url.len());
            if start != 0 {
                drop(item.url.drain(..start));
            }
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
        let body = br#"{
            "urls":["https://a.com/1.zip","https://b.com/2.zip"],
            "saveDir":"D:/dl","referrer":"https://p.com/","cookies":"s=1",
            "nameHints":{"pageTitle":"First report"},
            "browserSource":{"pageUrl":"https://p.com/report","firstUrl":"https://p.com/start"}
        }"#;
        let parsed = parse_batch(body).unwrap();
        let [dl] = parsed.as_slice() else {
            panic!("expected one legacy request")
        };
        assert_eq!(dl.url, "https://a.com/1.zip\nhttps://b.com/2.zip");
        assert_eq!(dl.save_dir, "D:/dl");
        assert_eq!(dl.referrer, "https://p.com/");
        assert_eq!(dl.cookies, "s=1");
        assert!(dl.name_hints.is_none());
        assert!(dl.browser_source.is_none());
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
    fn parse_batch_keeps_hls_intent_per_item() {
        let parsed = parse_batch(
            br#"{"items":[
                {"url":"https://radio.example/export","mimeType":"audio/x-mpegurl"},
                {"url":"https://radio.example/play","mimeType":"audio/x-mpegurl","hlsHint":true}
            ]}"#,
        )
        .unwrap();
        assert!(!parsed[0].hls_hint);
        assert!(parsed[1].hls_hint);
    }

    #[test]
    fn parse_batch_rejects_invalid_input() {
        let cases: &[&[u8]] = &[
            br#"{"urls":[]}"#,
            br#"{"items":[]}"#,
            br#"{"items":[{"url":"https://a/one.zip"},{}]}"#,
            br#"{"items":[{"url":" "}]}"#,
            br#"{"items":[{"url":"https://a/one.zip\nhttps://a/two.zip"}]}"#,
            br#"{"items":[{"url":"https://a/one.zip\rhttps://a/two.zip"}]}"#,
            br#"{}"#,
            b"not json",
        ];
        for body in cases {
            assert!(parse_batch(body).is_err(), "expected error for {body:?}");
        }
    }
}
