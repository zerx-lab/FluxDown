//! Local-only subscription file boundary. Only whitelisted rows enter the RSS port.

use serde_json::Value;
use std::io::Read;

pub(super) const FAILED: &str = "rssTransferFailed";
const LIMIT: &str = "rssTransferTooLarge";
const MAX_BYTES: usize = 1 << 20;
const MAX_ROWS: usize = 500;
const CREDENTIALS: &[&str] = &[
    "token",
    "passkey",
    "password",
    "secret",
    "apikey",
    "api-key",
    "api_key",
    "auth",
    "signature",
    "session",
    "cookie",
    "bearer",
    "access-key",
    "access_key",
    "private-key",
    "private_key",
    "credential",
    "login",
];
const SHORT_KEYS: &[&str] = &["key", "sig", "pass", "pwd"];

type Result<T, E = &'static str> = std::result::Result<T, E>;

fn opaque_segment(part: &str) -> bool {
    part.len() >= 24
        || part
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|run| run.len() >= 16)
        || part.split(['.', '~']).any(|run| {
            run.len() >= 16
                && [
                    run.bytes().any(|c| c.is_ascii_lowercase()),
                    run.bytes().any(|c| c.is_ascii_uppercase()),
                    run.bytes().any(|c| c.is_ascii_digit()),
                ]
                .into_iter()
                .filter(|present| *present)
                .count()
                    >= 2
        })
}

fn portable_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if url.len() > 4096
        || !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.contains(['\\', '@', '?', '#', '%', '=', ';', '&'])
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let mut parts = rest.split('/');
    let Some(host) = parts.next().filter(|host| !host.is_empty()) else {
        return false;
    };
    if host.starts_with(':')
        || (!host.starts_with('[')
            && host
                .split(':')
                .next()
                .is_some_and(|name| name.split('.').any(opaque_segment)))
    {
        return false;
    }
    // Check the original segments, before any URL parser can remove dot segments.
    parts.all(|part| {
        if opaque_segment(part)
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
        {
            return false;
        }
        let lower = part.to_ascii_lowercase();
        !SHORT_KEYS.contains(&lower.as_str()) && !CREDENTIALS.iter().any(|key| lower.contains(key))
    })
}

fn has_userinfo(text: &str) -> bool {
    text.match_indices("://").any(|(index, separator)| {
        let Some((prefix, rest)) = text.split_at_checked(index) else {
            return false;
        };
        prefix
            .bytes()
            .rev()
            .take_while(|b| b.is_ascii_alphanumeric() || b"+.-".contains(b))
            .any(|b| b.is_ascii_alphabetic())
            && rest
                .trim_start_matches(separator)
                .split(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
                .next()
                .is_some_and(|host| host.contains('@'))
    })
}

fn portable_text(text: &str, limit: usize) -> bool {
    if text.len() > limit || text.chars().any(char::is_control) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    !lower.contains("http://")
        && !lower.contains("https://")
        && !has_userinfo(&lower)
        && !lower
            .split("bearer")
            .skip(1)
            .any(|s| s.starts_with(char::is_whitespace))
        && !lower.match_indices([':', '=']).any(|(index, _)| {
            let prefix = lower.get(..index).unwrap_or_default().trim_end();
            prefix.ends_with("authorization")
                || CREDENTIALS
                    .iter()
                    .chain(SHORT_KEYS)
                    .any(|key| prefix.ends_with(key))
        })
}

fn portable(row: &Value) -> bool {
    const FLAGS: [&str; 6] = [
        "useRegex",
        "smartEpisode",
        "autoDownload",
        "startPaused",
        "notifyOnDownload",
        "sendReferer",
    ];
    let (Some(min), Some(max)) = (row["sizeMinBytes"].as_u64(), row["sizeMaxBytes"].as_u64())
    else {
        return false;
    };
    row.as_object().is_some_and(|map| map.len() == 14)
        && FLAGS.iter().all(|key| row[*key].is_boolean())
        && row["url"].as_str().is_some_and(portable_url)
        && row["name"].as_str().is_some_and(|s| portable_text(s, 512))
        && ["includePattern", "excludePattern"]
            .iter()
            .all(|key| row[*key].as_str().is_some_and(|s| portable_text(s, 2048)))
        && matches!(row["intervalMinutes"].as_i64(), Some(1..=2_147_483_647))
        && matches!(row["maxPerFetch"].as_u64(), Some(1..=100))
        && min.max(max) <= 9_007_199_254_740_991
        && (max == 0 || min <= max)
}

fn sources(bytes: &[u8]) -> Result<Vec<Value>> {
    if bytes.len() > MAX_BYTES {
        return Err(LIMIT);
    }
    let mut root: Value = serde_json::from_slice(bytes).map_err(|_| FAILED)?;
    if root.as_object().is_none_or(|map| map.len() != 2) || root["version"].as_u64() != Some(1) {
        return Err(FAILED);
    }
    let Value::Array(rows) = root["sources"].take() else {
        return Err(FAILED);
    };
    if rows.len() > MAX_ROWS {
        return Err(LIMIT);
    }
    Ok(rows)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Status {
    Invalid,
    Duplicate,
    Ready,
    Imported,
}

pub(super) struct Preview {
    bytes: Vec<u8>,
    pub labels: Vec<String>,
    pub statuses: Vec<Status>,
}

impl Preview {
    pub fn read(reader: impl Read) -> Result<(Self, Vec<Value>)> {
        let mut bytes = Vec::new();
        reader
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| FAILED)?;
        let mut rows = sources(&bytes)?;
        if rows.is_empty() {
            return Err("rssTransferEmpty");
        }
        let mut labels = Vec::with_capacity(rows.len());
        let mut statuses = Vec::with_capacity(rows.len());
        rows.retain(|row| {
            if !portable(row) {
                labels.push(String::new());
                statuses.push(Status::Invalid);
                return false;
            }
            let name = row["name"].as_str().unwrap_or_default().trim();
            let url = row["url"].as_str().unwrap_or_default();
            labels.push(if name.is_empty() {
                url.to_owned()
            } else {
                format!("{name} · {url}")
            });
            statuses.push(Status::Ready);
            true
        });
        Ok((
            Self {
                bytes,
                labels,
                statuses,
            },
            rows,
        ))
    }

    // Never reopen a path the user (or a sync service) may have replaced during preview.
    pub fn confirmed(&self) -> Result<Vec<Value>> {
        Ok(sources(&self.bytes)?
            .into_iter()
            .zip(&self.statuses)
            .filter_map(|(row, status)| (*status == Status::Ready).then_some(row))
            .collect())
    }
}

/// Map compact RPC indices back into the original file, including local rejections.
pub(super) fn reconcile(statuses: &mut [Status], reply: &Value, imported: bool) -> Result<()> {
    let rows = reply["rows"].as_array().ok_or(FAILED)?;
    let mut pending = statuses
        .iter_mut()
        .filter(|status| **status == Status::Ready);
    let mut count = 0;
    for (index, row) in rows.iter().enumerate() {
        if row["index"].as_u64().and_then(|n| usize::try_from(n).ok()) != Some(index) {
            return Err(FAILED);
        }
        let status = pending.next().ok_or(FAILED)?;
        *status = match row["status"].as_str() {
            Some("ready") if !imported => Status::Ready,
            Some("imported") if imported => Status::Imported,
            Some("duplicate") => Status::Duplicate,
            Some("invalid") => Status::Invalid,
            _ => return Err(FAILED),
        };
        if matches!(status, Status::Ready | Status::Imported) {
            count += 1;
        }
    }
    if pending.next().is_some() || reply["count"].as_u64() != Some(count) {
        return Err(FAILED);
    }
    Ok(())
}

pub(super) struct Export {
    pub file: String,
    pub count: usize,
    pub omitted: u64,
}

impl Export {
    pub fn parse(mut reply: Value) -> Result<Self> {
        if reply["tooLarge"].as_bool() == Some(true) {
            return Err(LIMIT);
        }
        let Some(Value::String(file)) = reply.get_mut("file").map(Value::take) else {
            return Err(FAILED);
        };
        let rows = sources(file.as_bytes())?;
        let count = rows.len();
        if reply["count"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            != Some(count)
            || !rows.iter().all(portable)
        {
            return Err(FAILED);
        }
        Ok(Self {
            file,
            count,
            omitted: reply["omitted"].as_u64().ok_or(FAILED)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Export, FAILED, LIMIT, MAX_BYTES, MAX_ROWS, Preview, Status, reconcile};
    use serde_json::{Value, json};

    fn feed() -> Value {
        json!({
            "url": "https://example.org/rss.xml", "name": "媒体  News",
            "intervalMinutes": 30, "includePattern": "S[0-9]+", "excludePattern": "",
            "useRegex": true, "smartEpisode": false, "sizeMinBytes": 4_294_967_296_u64,
            "sizeMaxBytes": 0, "maxPerFetch": 10, "autoDownload": true, "startPaused": false,
            "notifyOnDownload": true, "sendReferer": false
        })
    }

    fn file(rows: Vec<Value>) -> String {
        json!({"version": 1, "sources": rows}).to_string()
    }

    #[test]
    fn export_round_trip_preserves_fields_without_host_authority() -> Result<(), &'static str> {
        let row = feed();
        let export =
            Export::parse(json!({"file": file(vec![row.clone()]), "count": 1, "omitted": 2}))?;
        assert_eq!((export.count, export.omitted), (1, 2));
        let (preview, rows) = Preview::read(export.file.as_bytes())?;
        assert_eq!(rows, vec![row]);
        assert_eq!(preview.confirmed()?, rows);
        assert_eq!(preview.labels, ["媒体  News · https://example.org/rss.xml"]);
        Ok(())
    }

    #[test]
    fn credentials_and_injected_authority_never_reach_preview() -> Result<(), &'static str> {
        let mut bad = Vec::new();
        for url in [
            "https://me:secret@example.org/feed",
            "https://example.org/rss?token=secret",
            "https://example.org/rss#secret",
            "https://example.org/%2574oken/secret",
            "https://example.org/key/secret",
            "https://example.org/SESSION/../rss",
            "https://example.org/123456789012345678901234",
            "file:///Users/me/Downloads",
            "https://example.org/0123456789abcdef",
            "https://example.org/0123456789ABCDEF.xml",
            "https://0123456789abcdef0123456789abcdef.feeds.example.org/rss",
            "https://example.org/Za02Wpd9QW-ya_24",
            "sftp://example.org/inbox",
        ] {
            let mut row = feed();
            row["url"] = json!(url);
            bad.push(row);
        }
        for (key, value) in [
            ("cookie", json!("secret")),
            ("providerId", json!("folder")),
            ("providerConfig", json!({"folderId":"private"})),
            ("enabled", json!(true)),
            ("name", json!("Bearer secret")),
            ("excludePattern", json!("api_key:secret")),
            ("name", json!("Feed ftp://alice:private@example.org/feed")),
            (
                "includePattern",
                json!("custom+feed://alice@example.org/feed"),
            ),
            ("includePattern", json!("https://example.org/?secret")),
            ("maxPerFetch", json!(101)),
            ("sizeMaxBytes", json!(20)),
            ("intervalMinutes", json!(0)),
            ("autoDownload", Value::Null),
        ] {
            let mut row = feed();
            row[key] = value;
            bad.push(row);
        }
        let raw = file(bad);
        let (preview, rows) = Preview::read(raw.as_bytes())?;
        assert!(rows.is_empty());
        assert!(preview.labels.iter().all(String::is_empty));
        assert!(preview.confirmed()?.is_empty());
        assert!(
            Export::parse(json!({"file":raw,"count":preview.labels.len(),"omitted":0})).is_err()
        );
        Ok(())
    }

    #[test]
    fn preview_indices_skip_local_rejections_and_never_revive_duplicates()
    -> Result<(), &'static str> {
        let mut changed = feed();
        changed["includePattern"] = json!("other");
        let raw = file(vec![Value::Null, feed(), feed(), changed.clone(), feed()]);
        let (mut preview, rows) = Preview::read(raw.as_bytes())?;
        assert_eq!(rows.len(), 4);
        reconcile(
            &mut preview.statuses,
            &json!({"count":2, "rows":[
                {"index":0,"status":"ready"}, {"index":1,"status":"duplicate"},
                {"index":2,"status":"ready"}, {"index":3,"status":"invalid"}
            ]}),
            false,
        )?;
        assert_eq!(preview.confirmed()?, vec![feed(), changed]);
        reconcile(
            &mut preview.statuses,
            &json!({"count":1, "rows":[
                {"index":0,"status":"duplicate"}, {"index":1,"status":"imported"}
            ]}),
            true,
        )?;
        assert_eq!(
            preview.statuses,
            [
                Status::Invalid,
                Status::Duplicate,
                Status::Duplicate,
                Status::Imported,
                Status::Invalid,
            ]
        );
        Ok(())
    }

    #[test]
    fn malformed_or_over_limit_files_fail_before_any_submission() -> Result<(), &'static str> {
        for raw in [
            r#"{"version":2,"sources":[]}"#,
            r#"{"version":1,"sources":null}"#,
            r#"{"version":1,"sources":[],"cookie":"secret"}"#,
            r#"{"version":1}"#,
            "[]",
            "{",
        ] {
            assert!(matches!(Preview::read(raw.as_bytes()), Err(FAILED)));
        }
        assert!(matches!(Preview::read(&[0xff][..]), Err(FAILED)));
        assert!(matches!(
            Export::parse(json!({"tooLarge": true, "file": "", "count": 0, "omitted": 501})),
            Err(LIMIT)
        ));
        assert!(matches!(
            Preview::read(file(vec![]).as_bytes()),
            Err("rssTransferEmpty")
        ));
        let raw = file(vec![feed(); MAX_ROWS]);
        let (_, rows) = Preview::read(raw.as_bytes())?;
        assert_eq!(rows.len(), MAX_ROWS);
        assert!(matches!(
            Preview::read(file(vec![Value::Null; MAX_ROWS + 1]).as_bytes()),
            Err(LIMIT)
        ));
        let mut bytes = raw.into_bytes();
        bytes.resize(MAX_BYTES, b' ');
        assert_eq!(Preview::read(bytes.as_slice())?.1.len(), MAX_ROWS);
        bytes.push(b' ');
        assert!(matches!(Preview::read(bytes.as_slice()), Err(LIMIT)));
        Ok(())
    }

    #[test]
    fn missing_or_mismatched_preview_reply_is_not_confirmable() {
        for reply in [
            json!({"count":0,"rows":[]}),
            json!({"count":1,"rows":[{"index":1,"status":"ready"}]}),
            json!({"count":0,"rows":[{"index":0,"status":"ready"}]}),
            json!({"count":1,"rows":[{"index":0,"status":"imported"}]}),
        ] {
            assert_eq!(reconcile(&mut [Status::Ready], &reply, false), Err(FAILED));
        }
    }
}
