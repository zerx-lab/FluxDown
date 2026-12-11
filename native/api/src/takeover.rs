//! 油猴脚本接管端点的请求体解析（`/download`、`/download/batch`）。
//!
//! 端点语义：请求进入宿主的「外部下载」流程（桌面端弹快速下载确认框），
//! 与浏览器扩展 NMH 走完全相同的处理路径。

use serde::Deserialize;
use serde_json::Value;

use fluxdown_protocol::daemon::DownloadRequest;

const UNSUPPORTED_BATCH_CONTEXT: &str =
    "batch items cannot carry a non-GET method, body or audio track";

/// 解析批量下载请求体。
///
/// 支持两种形态：
/// - `{ "urls": ["u1","u2"], "saveDir": "", "referrer": "", "cookies": "", "headers": {} }`
/// - `{ "items": [ { ...DownloadRequest }, ... ] }`（取各项 url，共享首个非空 saveDir/cookies/referrer）
///
/// 统一合并为**单个** [`DownloadRequest`]，`url` 以换行符连接 —— 与 GPUI/Web 新建下载框
/// 「按换行拆分批量创建」的既有约定一致，用户只需确认一次。
pub(crate) fn parse_batch(body: &[u8]) -> Result<DownloadRequest, String> {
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
            return Err(UNSUPPORTED_BATCH_CONTEXT.to_owned());
        }
        request.filename.clear();
        request.mime_type = None;
        request.routing_hints = None;
        return Ok(request);
    }

    // 形态 B：items 数组（每项是一个 DownloadRequest）
    if let Some(items) = v.get("items").and_then(|i| i.as_array()) {
        let parsed: Vec<DownloadRequest> = items
            .iter()
            .map(DownloadRequest::deserialize)
            .collect::<Result<_, _>>()
            .map_err(|error| format!("invalid batch item: {error}"))?;
        if parsed.iter().any(|request| !request.allows_url_split()) {
            return Err(UNSUPPORTED_BATCH_CONTEXT.to_owned());
        }
        if parsed.is_empty() {
            return Err("items is empty or invalid".to_string());
        }
        let joined = parsed
            .iter()
            .map(|d| d.url.as_str())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if joined.is_empty() {
            return Err("no valid urls in items".to_string());
        }
        // 共享首个非空 cookies / referrer / headers。
        let cookies = parsed
            .iter()
            .map(|d| d.cookies.clone())
            .find(|c| !c.is_empty())
            .unwrap_or_default();
        let referrer = parsed
            .iter()
            .map(|d| d.referrer.clone())
            .find(|r| !r.is_empty())
            .unwrap_or_default();
        let save_dir = parsed
            .iter()
            .map(|d| d.save_dir.clone())
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let headers = parsed
            .iter()
            .find_map(|d| d.headers.clone().filter(|h| !h.is_empty()));
        return Ok(DownloadRequest {
            url: joined,
            filename: String::new(),
            save_dir,
            referrer,
            cookies,
            headers,
            file_size: None,
            mime_type: None,
            method: None,
            body: None,
            audio_url: None,
            routing_hints: None,
        });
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
        let dl = parse_batch(body).unwrap();
        assert_eq!(dl.url, "https://a.com/1.zip\nhttps://b.com/2.zip");
        assert_eq!(dl.save_dir, "D:/dl");
        assert_eq!(dl.referrer, "https://p.com/");
        assert_eq!(dl.cookies, "s=1");
    }

    #[test]
    fn parse_batch_items_form_uses_first_non_empty_cookies() {
        let body = br#"{"items":[{"url":"https://a.com/1.zip","cookies":"s=1"},{"url":"https://b.com/2.zip","saveDir":"D:/dl"}]}"#;
        let dl = parse_batch(body).unwrap();
        assert_eq!(dl.url, "https://a.com/1.zip\nhttps://b.com/2.zip");
        assert_eq!(dl.cookies, "s=1");
        assert_eq!(dl.save_dir, "D:/dl");
    }

    #[test]
    fn parse_batch_refuses_to_flatten_replay_request_context() {
        let cases: &[&[u8]] = &[
            br#"{"urls":["https://a.com/1.zip"],"method":"POST"}"#,
            br#"{"items":[{"url":"https://a.com/1.zip","audioUrl":"https://a.com/audio"}]}"#,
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
