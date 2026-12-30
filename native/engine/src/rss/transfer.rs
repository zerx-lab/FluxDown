//! Portable RSS files contain no machine-local authority or runtime state.

use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use super::{RssManager, merge_runtime_from_memory, unix_now};
use crate::error::DbError;
use crate::model::{MAX_PER_FETCH_RANGE, MIN_INTERVAL_MINUTES, RSS_PROVIDER_ID, RssSourceInfo};

const MAX_ROWS: usize = 500;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

fn invalid() -> DbError {
    DbError::InvalidConfig("invalidTransfer".into())
}

#[derive(Serialize)]
struct File<'a, T> {
    version: u8,
    sources: &'a [T],
}

// Measure the portable file, not the surrounding RPC, without duplicating its payload.
struct ByteLimit(usize);

impl Write for ByteLimit {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Portable<'a> {
    url: &'a str,
    name: &'a str,
    interval_minutes: i32,
    include_pattern: &'a str,
    exclude_pattern: &'a str,
    use_regex: bool,
    smart_episode: bool,
    size_min_bytes: i64,
    size_max_bytes: i64,
    max_per_fetch: i32,
    auto_download: bool,
    start_paused: bool,
    notify_on_download: bool,
    send_referer: bool,
}

impl<'a> From<&'a RssSourceInfo> for Portable<'a> {
    fn from(source: &'a RssSourceInfo) -> Self {
        Self {
            url: &source.url,
            name: &source.name,
            interval_minutes: source.interval_minutes,
            include_pattern: &source.include_pattern,
            exclude_pattern: &source.exclude_pattern,
            use_regex: source.use_regex,
            smart_episode: source.smart_episode,
            size_min_bytes: source.size_min_bytes,
            size_max_bytes: source.size_max_bytes,
            max_per_fetch: source.max_per_fetch,
            auto_download: source.auto_download,
            start_paused: source.start_paused,
            notify_on_download: source.notify_on_download,
            send_referer: source.send_referer,
        }
    }
}

// Inspect the original path before URL parsing can erase dot segments. Escapes are
// deliberately not decoded: an encoded (or multiply encoded) secret is not portable.
fn portable_url(raw: &str) -> Option<Url> {
    static CREDENTIAL: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i)[0-9a-f]{16,}|token|passkey|password|secret|api[-_]?key|auth|signature|session|cookie|bearer|access[-_]key|private[-_]key|credential|login|^(?:key|sig|pass|pwd)$",
        )
    });
    if raw.len() > 4096
        || raw.contains(['\\', '@', '?', '#', '%', '=', ';', '&'])
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || rest.is_empty()
        || rest.starts_with('/')
    {
        return None;
    }
    let credential = CREDENTIAL.as_ref().ok()?;
    let authority = rest.split('/').next()?;
    if !authority.starts_with('[')
        && authority.split(':').next()?.split('.').any(|label| {
            label.len() >= 24
                || mixed_token(label)
                || label
                    .split(|c: char| !c.is_ascii_hexdigit())
                    .any(|run| run.len() >= 16)
        })
    {
        return None;
    }
    for segment in rest.split('/').skip(1) {
        if segment.len() >= 24
            || !segment
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
            || credential.is_match(segment)
            || segment.split(['.', '~']).any(mixed_token)
        {
            return None;
        }
    }
    let url = Url::parse(raw).ok()?;
    url.has_host().then_some(url)
}

fn mixed_token(part: &str) -> bool {
    if part.len() < 16 {
        return false;
    }
    let lower = part.bytes().any(|c| c.is_ascii_lowercase());
    let upper = part.bytes().any(|c| c.is_ascii_uppercase());
    (lower && upper) || ((lower || upper) && part.bytes().any(|c| c.is_ascii_digit()))
}

fn portable_text(text: &str, limit: usize) -> bool {
    static CREDENTIAL: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:token|passkey|password|secret|api[-_]?key|auth(?:orization)?|signature|session|cookie|bearer|access[-_]key|private[-_]key|credential|login|key|sig|pass|pwd)\s*[:=]|bearer\s+|https?://|[a-z][a-z0-9+.-]*://[^/\s?#]*@",
        )
    });
    text.len() <= limit
        && !text.chars().any(char::is_control)
        && CREDENTIAL
            .as_ref()
            .is_ok_and(|pattern| !pattern.is_match(text))
}

#[derive(Hash, PartialEq, Eq)]
struct Identity<'a> {
    url: Url,
    include: &'a str,
    exclude: &'a str,
    regex: bool,
    smart_episode: bool,
    min: i64,
    max: i64,
}

impl<'a> Portable<'a> {
    fn identity(&self, url: Url) -> Identity<'a> {
        Identity {
            url,
            include: self.include_pattern.trim(),
            exclude: self.exclude_pattern.trim(),
            regex: self.use_regex,
            smart_episode: self.smart_episode,
            min: self.size_min_bytes,
            max: self.size_max_bytes,
        }
    }

    fn validated(&self) -> Option<Identity<'a>> {
        if self.interval_minutes < MIN_INTERVAL_MINUTES
            || !(MAX_PER_FETCH_RANGE.0..=MAX_PER_FETCH_RANGE.1).contains(&self.max_per_fetch)
            || !(0..=MAX_SAFE_INTEGER).contains(&self.size_min_bytes)
            || !(0..=MAX_SAFE_INTEGER).contains(&self.size_max_bytes)
            || (self.size_max_bytes != 0 && self.size_min_bytes > self.size_max_bytes)
            || !portable_text(self.name, 512)
            || !portable_text(self.include_pattern, 2048)
            || !portable_text(self.exclude_pattern, 2048)
        {
            return None;
        }
        let url = portable_url(self.url)?;
        if self.use_regex {
            // Match filter::Matcher::build, but never silently import its fail-open fallback.
            for pattern in [self.include_pattern, self.exclude_pattern] {
                let expr = pattern.trim();
                if !expr.is_empty() {
                    Regex::new(&format!("(?i){expr}")).ok()?;
                }
            }
        }
        Some(self.identity(url))
    }

    fn into_source(self, position: i32, updated_at: i64) -> RssSourceInfo {
        let mut source = RssSourceInfo {
            source_id: uuid::Uuid::new_v4().to_string(),
            position,
            updated_at,
            enabled: false,
            include_existing: false,
            url: self.url.into(),
            name: self.name.into(),
            interval_minutes: self.interval_minutes,
            include_pattern: self.include_pattern.into(),
            exclude_pattern: self.exclude_pattern.into(),
            use_regex: self.use_regex,
            smart_episode: self.smart_episode,
            size_min_bytes: self.size_min_bytes,
            size_max_bytes: self.size_max_bytes,
            max_per_fetch: self.max_per_fetch,
            auto_download: self.auto_download,
            start_paused: self.start_paused,
            notify_on_download: self.notify_on_download,
            send_referer: self.send_referer,
            ..Default::default()
        };
        source.normalize();
        source
    }
}

fn export(sources: &[RssSourceInfo]) -> Result<Value, DbError> {
    let too_large = || json!({"tooLarge":true, "file":"", "count":0, "omitted":sources.len()});
    let mut rows = Vec::new();
    for source in sources {
        if source.provider_id != RSS_PROVIDER_ID
            || !source.provider_config.trim().is_empty()
            || !source.cookies.trim().is_empty()
        {
            continue;
        }
        let row = Portable::from(source);
        if row.validated().is_some() {
            if rows.len() == MAX_ROWS {
                return Ok(too_large());
            }
            rows.push(row);
        }
    }
    let file = serde_json::to_string(&File {
        version: 1,
        sources: &rows,
    })
    .map_err(|_| invalid())?;
    if file.len() > MAX_BYTES {
        return Ok(too_large());
    }
    let mut response = json!({"omitted": sources.len() - rows.len(), "count": rows.len()});
    response["file"] = Value::String(file);
    Ok(response)
}

impl RssManager {
    /// Export, preview or append portable subscriptions. No action fetches a feed.
    ///
    /// ```no_run
    /// # async fn example(manager: &mut fluxdown_engine::rss::RssManager) -> anyhow::Result<()> {
    /// let result = manager.transfer(serde_json::json!({"action":"export"})).await?;
    /// assert!(result["file"].is_string());
    /// # Ok(()) }
    /// ```
    pub async fn transfer(&mut self, params: Value) -> Result<Value, DbError> {
        let request = params.as_object().ok_or_else(invalid)?;
        let commit = match request.get("action").and_then(Value::as_str) {
            Some("export") if request.len() == 1 => {
                return export(&self.db.load_all_rss_sources().await?);
            }
            Some("preview") if request.len() == 2 => false,
            Some("import") if request.len() == 2 => true,
            _ => return Err(invalid()),
        };
        let sources = request
            .get("sources")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        if sources.len() > MAX_ROWS {
            return Err(invalid());
        }
        serde_json::to_writer(
            ByteLimit(MAX_BYTES),
            &File {
                version: 1,
                sources,
            },
        )
        .map_err(|_| invalid())?;

        // The actor serializes writes. Read once *before* inserting: a failed earlier
        // reload must never turn a committed source into a new candidate on retry.
        let mut current = self.db.load_all_rss_sources().await?;
        let mut known = HashSet::with_capacity(current.len() + sources.len());
        for source in &current {
            if source.provider_id == RSS_PROVIDER_ID
                && let Ok(url) = Url::parse(&source.url)
            {
                known.insert(Portable::from(source).identity(url));
            }
        }
        let mut rows = Vec::with_capacity(sources.len());
        let mut accepted = Vec::new();
        let mut count = 0;
        let mut position = current.last().map_or(-1, |s| s.position);
        let updated_at = unix_now();
        for (index, value) in sources.iter().enumerate() {
            let candidate = value
                .as_object()
                .and_then(|_| Portable::deserialize(value).ok())
                .and_then(|row| row.validated().map(|key| known.insert(key).then_some(row)));
            let status = match candidate {
                None => "invalid",
                Some(None) => "duplicate",
                Some(Some(row)) => {
                    count += 1;
                    if commit {
                        position = position.checked_add(1).ok_or_else(invalid)?;
                        accepted.push(row.into_source(position, updated_at));
                        "imported"
                    } else {
                        "ready"
                    }
                }
            };
            rows.push(json!({"index": index, "status": status}));
        }
        if !accepted.is_empty() {
            self.db.insert_rss_sources(&accepted).await?;
            // No fallible reload after commit. Existing badges came from the same
            // snapshot, and new disabled sources have neither items nor runtime.
            merge_runtime_from_memory(&mut current, &self.sources);
            current.append(&mut accepted);
            self.sources = current;
            self.emit_sources_snapshot();
        }
        let mut response = json!({"count": count});
        response["rows"] = Value::Array(rows);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::{MAX_BYTES, MAX_ROWS, RssManager, RssSourceInfo, export};
    use crate::events::{EngineEvent, EventSink};
    use crate::rss::{due_sources, unix_now};
    use crate::{db::Db, error::DbError};

    #[derive(Default)]
    struct Snapshots(Mutex<Vec<Vec<RssSourceInfo>>>);

    impl EventSink for Snapshots {
        fn emit(&self, event: EngineEvent) {
            if let EngineEvent::RssSourcesChanged(sources) = event {
                self.0.lock().expect("snapshot lock").push(sources);
            }
        }
    }

    async fn manager() -> Result<(RssManager, Arc<Snapshots>), DbError> {
        let sink = Arc::new(Snapshots::default());
        let manager = RssManager::new(Db::connect("sqlite::memory:").await?, sink.clone());
        Ok((manager, sink))
    }

    fn row(url: &str) -> Value {
        json!({
            "name": "订阅", "url": url, "intervalMinutes": 17,
            "includePattern": "1080p", "excludePattern": "dub",
            "useRegex": true, "smartEpisode": true, "sizeMinBytes": 123,
            "sizeMaxBytes": 5_000_000_000_i64, "maxPerFetch": 100,
            "autoDownload": true, "startPaused": true,
            "notifyOnDownload": false, "sendReferer": false
        })
    }

    #[tokio::test]
    async fn roundtrip_excludes_authority_and_remains_dormant_after_restart() -> anyhow::Result<()>
    {
        let (mut origin, _) = manager().await?;
        let url = "https://example.org/feed";
        let mut source = RssSourceInfo {
            source_id: "original".into(),
            url: url.into(),
            name: "订阅".into(),
            interval_minutes: 17,
            include_pattern: "1080p".into(),
            exclude_pattern: "dub".into(),
            use_regex: true,
            smart_episode: true,
            size_min_bytes: 123,
            size_max_bytes: 5_000_000_000,
            max_per_fetch: 100,
            start_paused: true,
            notify_on_download: false,
            send_referer: false,
            include_existing: true,
            save_dir: "/local".into(),
            queue_id: "local".into(),
            user_agent: "local".into(),
            proxy_url: "http://local".into(),
            last_error: "local".into(),
            last_fetch_at: 1000,
            seeded: true,
            ..Default::default()
        };
        origin.db.insert_rss_source(&source).await?;
        let result = origin.transfer(json!({"action":"export"})).await?;
        let file: Value = serde_json::from_str(result["file"].as_str().expect("file"))?;
        assert_eq!(file, json!({"version":1,"sources":[row(url)]}));
        let (mut target, sink) = manager().await?;
        let result = target
            .transfer(json!({"action":"import","sources":file["sources"]}))
            .await?;
        assert_eq!(
            result,
            json!({"rows":[{"index":0,"status":"imported"}],"count":1})
        );
        let mut restored = RssManager::new(target.db.clone(), sink.clone());
        restored.load().await;
        assert_eq!(restored.sources(), target.sources());
        assert!(due_sources(unix_now(), restored.sources(), |_| false).is_empty());
        assert!(target.in_flight.is_empty() && target.pending_refreshes.is_empty());
        let imported = restored.sources().first().expect("persisted");
        uuid::Uuid::parse_str(&imported.source_id)?;
        assert!(imported.updated_at > 0);
        source.source_id.clone_from(&imported.source_id);
        source.updated_at = imported.updated_at;
        source.enabled = false;
        source.include_existing = false;
        source.save_dir.clear();
        source.queue_id.clear();
        source.user_agent.clear();
        source.proxy_url.clear();
        source.last_error.clear();
        source.last_fetch_at = 0;
        source.seeded = false;
        assert_eq!(imported, &source);
        assert_eq!(sink.0.lock().expect("lock").as_slice(), &[vec![source]]);
        Ok(())
    }

    #[tokio::test]
    async fn private_and_malformed_rows_never_escape_or_reserve_an_identity() -> anyhow::Result<()>
    {
        let (mut m, sink) = manager().await?;
        let url = "https://example.org/feed";
        let mut unsafe_sources = Vec::new();
        let mut rows = Vec::new();
        for bad in [
            "file:///private",
            "https://user:secret@example.org/",
            "https://example.org/?id=1",
            "https://example.org/#",
            "https://example.org/token/../feed",
            "https://example.org/%2574oken",
            "https://example.org/PassKey/secret",
            "https://example.org/0123456789abcdef0123456789abcdef",
            "https:///example.org",
            "https://example.org/0123456789ABCDEF",
            "https://example.org/0123456789abcdef.xml",
            "https://0123456789abcdef0123456789abcdef.feeds.example.org/rss",
            "https://example.org/ghijklmnopqrstuv1.xml",
            "https://example.org/AbcDE_fgHI-jklmn",
        ] {
            unsafe_sources.push(RssSourceInfo {
                url: bad.into(),
                ..Default::default()
            });
            rows.push(row(bad));
        }
        for field in [
            "providerId",
            "providerConfig",
            "cookies",
            "queueId",
            "saveDir",
            "enabled",
        ] {
            let mut rejected = row(url);
            rejected[field] = json!("secret");
            rows.push(rejected);
        }
        for (key, value) in [
            ("name", json!("Authorization: secret")),
            ("name", json!("ftp://alice:private@example.org/feed")),
            ("includePattern", json!("custom+ftp://user@host/feed")),
            ("excludePattern", json!("prefix sftp://user:pass@host")),
            ("includePattern", json!("token=secret")),
            ("includePattern", json!("[")),
            ("excludePattern", json!(" ( ")),
            ("excludePattern", json!("x".repeat(2049))),
            ("intervalMinutes", json!(0)),
            ("maxPerFetch", json!(101)),
            ("sizeMinBytes", json!(-1)),
            ("sizeMaxBytes", json!(1)),
            ("sendReferer", Value::Null),
        ] {
            let mut rejected = row(url);
            rejected[key] = value;
            rows.push(rejected);
        }
        let base = RssSourceInfo {
            url: url.into(),
            ..Default::default()
        };
        unsafe_sources.extend([
            RssSourceInfo {
                provider_id: crate::subscription_local::FOLDER.into(),
                ..base.clone()
            },
            RssSourceInfo {
                provider_id: "plugin".into(),
                ..base.clone()
            },
            RssSourceInfo {
                name: "ftp://alice:private@example.org/feed".into(),
                ..base.clone()
            },
            RssSourceInfo {
                include_pattern: "custom+ftp://user@host/feed".into(),
                ..base.clone()
            },
            RssSourceInfo {
                exclude_pattern: "prefix sftp://user:pass@host".into(),
                ..base.clone()
            },
            RssSourceInfo {
                provider_config: "secret".into(),
                ..base.clone()
            },
            RssSourceInfo {
                use_regex: true,
                include_pattern: "[".into(),
                ..base.clone()
            },
            RssSourceInfo {
                use_regex: true,
                exclude_pattern: " ( ".into(),
                ..base.clone()
            },
            RssSourceInfo {
                cookies: "secret".into(),
                ..base
            },
        ]);
        let omitted = export(&unsafe_sources)?;
        assert_eq!(omitted["omitted"], unsafe_sources.len());
        assert_eq!(omitted["count"], 0);
        assert!(!omitted.to_string().contains("secret"));
        rows.push(row(url));
        let preview = m
            .transfer(json!({"action":"preview","sources":rows}))
            .await?;
        assert_eq!(preview["count"], 1);
        assert!(!preview.to_string().contains("secret"));
        let (last, others) = preview["rows"]
            .as_array()
            .expect("rows")
            .split_last()
            .expect("last");
        assert_eq!(last["status"], "ready");
        assert!(others.iter().all(|row| row["status"] == "invalid"));
        assert!(m.db.load_all_rss_sources().await?.is_empty());
        assert!(sink.0.lock().expect("lock").is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn literal_brackets_and_blank_regexes_remain_portable() -> anyhow::Result<()> {
        let (mut m, _) = manager().await?;
        let mut literal = row("https://example.org/0123456789abcde.xml");
        literal["useRegex"] = json!(false);
        literal["includePattern"] = json!("[");
        let mut regex = row("https://example.org/feed");
        regex["includePattern"] = json!("   ");
        regex["excludePattern"] = json!("(?-i:ABC)");
        let rows = json!([literal, regex]);
        let result = m
            .transfer(json!({"action":"import","sources":rows}))
            .await?;
        assert_eq!(result["count"], 2);
        let exported = m.transfer(json!({"action":"export"})).await?;
        let file: Value = serde_json::from_str(exported["file"].as_str().expect("file"))?;
        assert_eq!(file["sources"], rows);
        Ok(())
    }

    #[tokio::test]
    async fn stale_preview_rechecks_database_even_after_a_missed_reload() -> anyhow::Result<()> {
        let (mut m, sink) = manager().await?;
        let first = row("https://EXAMPLE.org:443/feed");
        let mut same = row("https://example.org/feed");
        same["name"] = json!("another");
        let mut other = same.clone();
        other["includePattern"] = json!("720p");
        let preview = m
            .transfer(json!({"action":"preview","sources":[first,same,other]}))
            .await?;
        assert_eq!(preview["count"], 2);
        assert_eq!(preview["rows"][1]["status"], "duplicate");
        let request = json!({"action":"import","sources":[first,other]});
        m.transfer(json!({"action":"import","sources":[same]}))
            .await?;
        m.sources.clear();
        let result = m.transfer(request.clone()).await?;
        assert_eq!(result["count"], 1);
        assert_eq!(result["rows"][0]["status"], "duplicate");
        assert_eq!(result["rows"][1]["status"], "imported");
        assert_eq!(m.sources().first().expect("original").name, "another");
        assert_eq!(m.sources().last().expect("new").include_pattern, "720p");
        m.sources.clear();
        assert_eq!(m.transfer(request).await?["count"], 0);
        assert_eq!(m.db.load_all_rss_sources().await?.len(), 2);
        assert_eq!(sink.0.lock().expect("lock").len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn failed_insert_rolls_back_without_changing_runtime_or_publishing() -> anyhow::Result<()>
    {
        let (mut m, sink) = manager().await?;
        let original = RssSourceInfo {
            source_id: "original".into(),
            url: "https://example.org/original".into(),
            position: 8,
            ..Default::default()
        };
        m.db.insert_rss_source(&original).await?;
        m.load().await;
        m.sources.first_mut().expect("loaded").last_fetch_at = 42;
        sqlx::query("CREATE TRIGGER reject_second BEFORE INSERT ON rss_sources WHEN NEW.position = 10 BEGIN SELECT RAISE(ABORT, 'rejected'); END")
            .execute(m.db.pool()).await?;
        let request = json!({"action":"import","sources":[row("https://example.org/a"),row("https://example.org/b")]});
        assert!(matches!(
            m.transfer(request.clone()).await,
            Err(DbError::Sqlx(_))
        ));
        assert_eq!(m.db.load_all_rss_sources().await?, vec![original]);
        assert_eq!(m.sources().len(), 1);
        assert!(sink.0.lock().expect("lock").is_empty());
        sqlx::query("DROP TRIGGER reject_second")
            .execute(m.db.pool())
            .await?;
        assert_eq!(m.transfer(request).await?["count"], 2);
        assert_eq!(m.sources().first().expect("original").last_fetch_at, 42);
        assert_eq!(m.sources().last().expect("last").position, 10);
        assert_eq!(
            m.sources().last().expect("last").url,
            "https://example.org/b"
        );
        assert_eq!(sink.0.lock().expect("lock").len(), 1);
        Ok(())
    }

    #[test]
    fn oversized_exports_do_not_return_partial_files() -> Result<(), DbError> {
        let mut sources = vec![
            RssSourceInfo {
                url: "https://example.org/feed".into(),
                ..Default::default()
            };
            MAX_ROWS + 1
        ];
        assert_eq!(
            export(&sources)?,
            json!({"tooLarge":true,"file":"","count":0,"omitted":MAX_ROWS + 1})
        );
        sources.truncate(MAX_ROWS);
        for source in &mut sources {
            source.include_pattern = "x".repeat(2048);
        }
        assert_eq!(
            export(&sources)?,
            json!({"tooLarge":true,"file":"","count":0,"omitted":MAX_ROWS})
        );
        Ok(())
    }

    #[tokio::test]
    async fn strict_envelopes_and_file_limits_are_atomic() -> anyhow::Result<()> {
        let (mut m, sink) = manager().await?;
        for request in [
            json!({"action":"export","sources":[]}),
            json!({"action":"import","sources":[],"version":1}),
            json!({"action":"preview","sources":null}),
            json!({"action":"import","sources":vec![Value::Null; MAX_ROWS + 1]}),
            json!({"action":"import","sources":["x".repeat(MAX_BYTES)]}),
        ] {
            assert!(
                matches!(m.transfer(request).await, Err(DbError::InvalidConfig(code)) if code == "invalidTransfer")
            );
        }
        assert_eq!(
            m.transfer(json!({"action":"import","sources":[]})).await?["count"],
            0
        );
        assert!(sink.0.lock().expect("lock").is_empty());
        let rows: Vec<_> = (0..MAX_ROWS)
            .map(|i| row(&format!("https://example.org/{i}")))
            .collect();
        let result = m
            .transfer(json!({"action":"import","sources":rows}))
            .await?;
        assert_eq!(result["count"], MAX_ROWS);
        assert_eq!(sink.0.lock().expect("lock").len(), 1);
        let exported = m.transfer(json!({"action":"export"})).await?;
        let file: Value = serde_json::from_str(exported["file"].as_str().expect("file"))?;
        assert_eq!(file["sources"], Value::Array(rows));
        Ok(())
    }
}
