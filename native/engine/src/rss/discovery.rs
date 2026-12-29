//! Interactive built-in RSS preview only. A declaration (including one selected by
//! the user) and every redirect are untrusted destinations, not new user input.

use crate::proxy_config::strict::{strict_route, uses_proxy};
use reqwest::cookie::{CookieStore, Jar};
use reqwest::{StatusCode, header, redirect::Policy};
use url::Url;

use super::{
    FEED_PARSERS, FETCH_TIMEOUT, FeedCandidate, FetchRequest, MAX_FEED_BYTES,
    PreviewFailure as Failure, ProxyConfig, ProxyMode, discovery_html, parse_feed_at, preview,
};
use crate::net_failure::{self, NetFailure};
use crate::subscription::ParsedFeed;
use crate::{auto_proxy, egress};

type Outcome = (String, Option<ParsedFeed>, Vec<FeedCandidate>);

pub(super) async fn validate(
    request: FetchRequest,
    global: ProxyConfig,
    page: Option<String>,
) -> Result<Outcome, Failure> {
    tokio::time::timeout(FETCH_TIMEOUT, run(request, global, page))
        .await
        .map_err(|_| Failure::Network(NetFailure::Timeout.code()))?
}

async fn run(
    request: FetchRequest,
    global: ProxyConfig,
    page: Option<String>,
) -> Result<Outcome, Failure> {
    let mut url = input_url(&request.url)?;
    let mut selected = page.is_some();
    let original = match page {
        Some(page) => input_url(&page)?,
        None => url.clone(),
    };
    let mut session = Session::new(request);
    if selected {
        check_transition(&original, &url)?;
        if original.origin() != url.origin() {
            session.request.cookies.clear();
        }
    }
    loop {
        // Persist the address the user verified, never a redirect's (possibly
        // temporary or signed) target. Only parsing uses the final response URL.
        let (base, body) = fetch(&mut session, &global, url.clone(), selected).await?;
        let permit = FEED_PARSERS.acquire().await.map_err(|_| Failure::Unknown)?;
        let (base, content) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let content = parse(body, &base, selected)?;
            Ok::<_, Failure>((base, content))
        })
        .await
        .map_err(|_| Failure::Unknown)??;
        match content {
            Content::Feed(feed) => return Ok((url.into(), Some(feed), Vec::new())),
            Content::Links(links) => {
                let candidates = candidates(links, &original, &base)?;
                if let [only] = &candidates[..]
                    && only.same_origin
                {
                    url = input_url(&only.url)?;
                    selected = true;
                } else {
                    return Ok((original.into(), None, candidates));
                }
            }
        }
    }
}

fn input_url(raw: &str) -> Result<Url, Failure> {
    let mut url = Url::parse(raw.trim()).map_err(|_| Failure::Invalid)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Failure::Unsupported);
    }
    if !url.username().is_empty() || url.password().is_some() || url.port() == Some(0) {
        return Err(Failure::Unsafe);
    }
    url.set_fragment(None);
    Ok(url)
}

fn check_transition(from: &Url, to: &Url) -> Result<(), Failure> {
    check_url_transition(from, to)?;
    preview::ensure_public_host(to).map_err(|_| Failure::Unsafe)
}

// A redirect of a user-entered URL may continue within its origin or upgrade
// the same host from HTTP to HTTPS. This does not confer trust on a discovered
// candidate or on any hop after an untrusted cross-origin transition.
fn trusted_redirect(from: &Url, to: &Url) -> bool {
    from.origin() == to.origin()
        || (from.scheme() == "http"
            && to.scheme() == "https"
            && from.host() == to.host()
            && (from.port().is_none() && to.port().is_none()
                || from.port_or_known_default() == to.port_or_known_default()))
}

fn check_url_transition(from: &Url, to: &Url) -> Result<(), Failure> {
    if !matches!(to.scheme(), "http" | "https")
        || !to.username().is_empty()
        || to.password().is_some()
        || to.port() == Some(0)
        || from.scheme() == "https" && to.scheme() != "https"
    {
        return Err(Failure::Unsafe);
    }
    Ok(())
}

fn candidates(
    links: Vec<(String, String)>,
    original: &Url,
    base: &Url,
) -> Result<Vec<FeedCandidate>, Failure> {
    if links.is_empty() {
        return Err(Failure::Missing);
    }
    let mut candidates = Vec::with_capacity(links.len());
    for (title, url) in links {
        let Ok(target) = input_url(&url) else {
            continue;
        };
        if check_transition(base, &target).is_err() {
            continue;
        }
        candidates.push(FeedCandidate {
            title,
            url,
            same_origin: target.origin() == original.origin() && target.origin() == base.origin(),
        });
    }
    if candidates.is_empty() {
        return Err(Failure::Unsafe);
    }
    Ok(candidates)
}

struct Body {
    bytes: Vec<u8>,
    html: bool,
}

enum Content {
    Feed(ParsedFeed),
    Links(Vec<(String, String)>),
}

fn parse(body: Body, base: &Url, selected: bool) -> Result<Content, Failure> {
    if let Ok(feed) = parse_feed_at(&body.bytes, Some(base)) {
        return Ok(Content::Feed(feed));
    }
    let bytes = body
        .bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&body.bytes)
        .trim_ascii_start();
    if bytes.is_empty() {
        return Err(Failure::Invalid);
    }
    if body.html || looks_like_html(bytes) {
        if selected {
            return Err(Failure::Invalid);
        }
        return discovery_html::discover(&body.bytes, base).map(Content::Links);
    }
    if matches!(bytes[0], b'<' | b'{' | b'[') {
        Err(Failure::Invalid)
    } else {
        Err(Failure::Unsupported)
    }
}

// Some sites omit Content-Type or serve the home page as text/plain. Only
// sniff document prefixes: a stray <link> inside arbitrary data is not HTML.
fn looks_like_html(mut bytes: &[u8]) -> bool {
    while let Some(comment) = bytes.strip_prefix(b"<!--") {
        let Some(end) = comment.windows(3).position(|part| part == b"-->") else {
            return false;
        };
        bytes = comment[end + 3..].trim_ascii_start();
    }
    let mut words = bytes.split(|b| b.is_ascii_whitespace() || *b == b'>');
    let prefix = words.next().unwrap_or_default();
    if prefix.eq_ignore_ascii_case(b"<!doctype") {
        return words
            .find(|word| !word.is_empty())
            .is_some_and(|word| word.eq_ignore_ascii_case(b"html"));
    }
    ["<html", "<head", "<link", "<meta", "<title", "<body"]
        .iter()
        .any(|tag| prefix.eq_ignore_ascii_case(tag.as_bytes()))
}

struct Session {
    request: FetchRequest,
    system_route: fn() -> Result<ProxyConfig, Failure>,
}

impl Session {
    fn new(request: FetchRequest) -> Self {
        Self {
            request,
            system_route,
        }
    }

    // A domain cookie would otherwise survive a change of port or subdomain.
    // Do not restore either set of credentials on a subsequent return hop.
    fn transition(&mut self, from: &Url, to: &Url, learned: &mut Jar) {
        if from.origin() != to.origin() {
            self.request.cookies.clear();
            *learned = Jar::default();
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn system_route() -> Result<ProxyConfig, Failure> {
    crate::proxy_config::verified_system_route().ok_or(Failure::Unsafe)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_route() -> Result<ProxyConfig, Failure> {
    Err(Failure::Unsupported)
}

enum Hop {
    Redirect(Url),
    Final(Body),
}

async fn fetch(
    session: &mut Session,
    global: &ProxyConfig,
    mut url: Url,
    mut derived: bool,
) -> Result<(Url, Body), Failure> {
    // Only redirects within this fetch may use server-issued credentials.
    // A discovered feed must work without the page visit, just like polling.
    let mut learned = Jar::default();
    for _ in 0..=5 {
        let proxy = strict_route(
            &session.request.proxy_url,
            global,
            &url,
            session.system_route,
            Failure::Unknown,
        )
        .await?;
        let mut result = attempt(session, &learned, &url, &proxy, derived).await;
        if proxy.mode == ProxyMode::Auto && !derived && matches!(result, Err(Failure::Network(_))) {
            let candidates =
                tokio::task::spawn_blocking(move || auto_proxy::resolve_candidates(&proxy))
                    .await
                    .map_err(|_| Failure::Unknown)?;
            for candidate in candidates {
                if !uses_proxy(&candidate.config, &url) {
                    continue;
                }
                result = attempt(session, &learned, &url, &candidate.config, false).await;
                if !matches!(result, Err(Failure::Network(_))) {
                    break;
                }
            }
        }
        match result? {
            Hop::Final(body) => return Ok((url, body)),
            Hop::Redirect(next) => {
                check_url_transition(&url, &next)?;
                derived |= !trusted_redirect(&url, &next);
                if derived {
                    preview::ensure_public_host(&next).map_err(|_| Failure::Unsafe)?;
                }
                session.transition(&url, &next, &mut learned);
                url = next;
            }
        }
    }
    Err(Failure::Limit)
}

pub(super) fn transport(error: reqwest::Error) -> Failure {
    if let Some(status) = error.status() {
        return Failure::Http(status.as_u16());
    }
    match net_failure::classify(&error.without_url()) {
        Some(kind) => Failure::Network(kind.code()),
        None => Failure::Unknown,
    }
}

async fn attempt(
    session: &Session,
    jar: &Jar,
    url: &Url,
    proxy: &ProxyConfig,
    derived: bool,
) -> Result<Hop, Failure> {
    let direct = ProxyConfig::default();
    let config = if uses_proxy(proxy, url) {
        if derived || proxy.host.is_empty() || proxy.port == 0 {
            return Err(Failure::Unsafe);
        }
        proxy
    } else {
        &direct
    };
    let builder = egress::client_builder(config, &session.request.user_agent)
        .map_err(|_| Failure::Unknown)?;
    let builder = if derived {
        preview::pin_public_host(url, builder)
            .await
            .map_err(|error| {
                if error.is::<std::io::Error>() {
                    Failure::Network(NetFailure::Dns.code())
                } else {
                    Failure::Unsafe
                }
            })?
    } else {
        builder
            .redirect(Policy::none())
            .referer(false)
            .cookie_store(false)
    };
    let client = builder.build().map_err(transport)?;
    let mut get = client.get(url.clone());
    let learned = jar.cookies(url);
    let cookies = crate::credential_scope::merge_cookies(
        &session.request.cookies,
        learned.as_ref().and_then(|value| value.to_str().ok()),
    );
    if !cookies.is_empty() {
        get = get.header(header::COOKIE, cookies.as_ref());
    }
    let mut response = get.send().await.map_err(transport)?;
    let status = response.status();
    if matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    ) {
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(Failure::Invalid)?;
        let mut next = url.join(location).map_err(|_| Failure::Invalid)?;
        next.set_fragment(None);
        if next.origin() == url.origin() {
            jar.set_cookies(
                &mut response.headers().get_all(header::SET_COOKIE).iter(),
                url,
            );
        }
        return Ok(Hop::Redirect(next));
    }
    if !status.is_success() {
        return Err(Failure::Http(status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_FEED_BYTES as u64)
    {
        return Err(Failure::Limit);
    }
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| {
            mime.trim().eq_ignore_ascii_case("text/html")
                || mime.trim().eq_ignore_ascii_case("application/xhtml+xml")
        });
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > MAX_FEED_BYTES - bytes.len() {
            return Err(Failure::Limit);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Hop::Final(Body { bytes, html }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy_config::rules::ProxyRuleSet;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn request(url: String) -> FetchRequest {
        FetchRequest {
            source_id: String::new(),
            provider_id: crate::model::RSS_PROVIDER_ID.into(),
            provider_config: String::new(),
            url,
            proxy_url: String::new(),
            cookies: "sid=private".into(),
            user_agent: String::new(),
            proxy: ProxyConfig::default(),
            egress: None,
        }
    }

    async fn serve_once(
        listener: &tokio::net::TcpListener,
        response: &str,
    ) -> anyhow::Result<String> {
        let (mut socket, _) = listener.accept().await?;
        let mut buffer = [0; 4096];
        let mut used = 0;
        while !buffer[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            let n = socket.read(&mut buffer[used..]).await?;
            anyhow::ensure!(n > 0, "incomplete preview request");
            used += n;
        }
        socket.write_all(response.as_bytes()).await?;
        socket.shutdown().await?;
        Ok(std::str::from_utf8(&buffer[..used])?.to_string())
    }

    // Only the pasted URL is allowed to hit this loopback server.
    async fn preview_response(response: &str) -> anyhow::Result<Result<Outcome, Failure>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/home", listener.local_addr()?);
        let serve = serve_once(&listener, response);
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(serve, validate(request(url), ProxyConfig::default(), None))
        })
        .await?;
        assert!(served?.contains("sid=private"));
        Ok(result)
    }

    #[tokio::test]
    async fn failed_system_probe_never_connects_or_retries_directly() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = Url::parse(&format!("http://{}/private", listener.local_addr()?))?;
        let mut session = Session::new(request(url.to_string()));
        session.system_route = || Err(Failure::Unsafe);
        let system = ProxyConfig::from_proxy_url(ProxyConfig::SYSTEM_SENTINEL);
        tokio::select! {
            result = fetch(&mut session, &system, url, false) => {
                assert_eq!(result.err(), Some(Failure::Unsafe));
            }
            connection = listener.accept() => {
                connection?;
                anyhow::bail!("sent a request after an unverifiable system probe");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn redirect_cookie_replaces_captured_value_only_within_this_origin() -> anyhow::Result<()>
    {
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let start = Url::parse(&format!("http://{}/home", first.local_addr()?))?;
        let other = Url::parse(&format!("http://{}/feed", second.local_addr()?))?;
        let mut session = Session::new(request(start.to_string()));
        session.request.cookies.push_str("; keep=yes");
        let proxy = ProxyConfig::default();
        let redirect = "HTTP/1.1 302 Found\r\nLocation: /feed\r\nSet-Cookie: sid=fresh; Path=/; HttpOnly\r\nConnection: close\r\n\r\n";
        let done = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let server = async {
            assert!(serve_once(&first, redirect).await?.contains("sid=private"));
            let same = serve_once(&first, done).await?;
            assert!(same.contains("sid=fresh") && same.contains("keep=yes"));
            assert!(!same.contains("sid=private"));
            for listener in [&second, &first] {
                let received = serve_once(listener, done).await?;
                assert!(!received.to_ascii_lowercase().contains("cookie:"));
            }
            Ok::<_, anyhow::Error>(())
        };
        // Exercise the actual per-hop HTTP transport with explicitly bound local
        // addresses. Production redirect validation still forbids cross-origin loopback.
        let client = async {
            let mut jar = Jar::default();
            let Ok(Hop::Redirect(next)) = attempt(&session, &jar, &start, &proxy, false).await
            else {
                anyhow::bail!("expected a redirect");
            };
            let mut current = start;
            for target in [&next, &other, &next] {
                session.transition(&current, target, &mut jar);
                anyhow::ensure!(matches!(
                    attempt(&session, &jar, target, &proxy, false).await,
                    Ok(Hop::Final(_))
                ));
                current = target.clone();
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::try_join!(server, client)
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn feed_fetch_cannot_reuse_page_login_or_restore_cleared_credentials()
    -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let page = Url::parse(&format!("http://{}/home", listener.local_addr()?))?;
        let feed = page.join("/feed")?;
        let mut session = Session::new(request(page.to_string()));
        let proxy = ProxyConfig::default();
        let page_response = "HTTP/1.1 200 OK\r\nSet-Cookie: sid=page-only; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let unauthorized = "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n";
        let server = async {
            assert!(
                serve_once(&listener, page_response)
                    .await?
                    .contains("sid=private")
            );
            let candidate = serve_once(&listener, unauthorized).await?;
            assert!(candidate.contains("sid=private") && !candidate.contains("page-only"));
            let after_return = serve_once(&listener, unauthorized).await?;
            assert!(!after_return.to_ascii_lowercase().contains("cookie:"));
            Ok::<_, anyhow::Error>(())
        };
        let client = async {
            // Use explicit local targets to exercise two independent fetches;
            // no derived-address guard is bypassed by production code.
            anyhow::ensure!(
                fetch(&mut session, &proxy, page.clone(), false)
                    .await
                    .is_ok()
            );
            let first = fetch(&mut session, &proxy, feed.clone(), false).await;
            assert_eq!(first.err(), Some(Failure::Http(401)));
            let other = Url::parse("https://remote.invalid/")?;
            let mut jar = Jar::default();
            session.transition(&page, &other, &mut jar);
            session.transition(&other, &page, &mut jar);
            let second = fetch(&mut session, &proxy, feed, false).await;
            assert_eq!(second.err(), Some(Failure::Http(401)));
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::try_join!(server, client)
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn same_origin_private_redirect_can_follow_the_user_entered_address() -> anyhow::Result<()>
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let start = format!("http://{}/home", listener.local_addr()?);
        let redirect = "HTTP/1.1 302 Found\r\nLocation: /feed\r\nConnection: close\r\n\r\n";
        let done = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<rss version=\"2.0\"><channel><title>Private</title><link>https://example.org/</link><description>none</description></channel></rss>";
        let server = async {
            serve_once(&listener, redirect).await?;
            let next = serve_once(&listener, done).await?;
            assert!(next.starts_with("GET /feed"));
            Ok::<_, anyhow::Error>(())
        };
        let client = validate(request(start.clone()), ProxyConfig::default(), None);
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(server, client)
        })
        .await?;
        served?;
        let (saved, feed, _) = result.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(saved, start);
        assert_eq!(
            feed.ok_or_else(|| anyhow::anyhow!("private feed missing"))?
                .title,
            "Private"
        );
        Ok(())
    }

    #[tokio::test]
    async fn same_origin_proxy_redirect_keeps_the_configured_proxy() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
        let start = "http://192.168.1.5/rss".to_owned();
        let redirect = "HTTP/1.1 302 Found\r\nLocation: /rss/\r\nConnection: close\r\n\r\n";
        let done = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<rss version=\"2.0\"><channel><title>Private</title><link>https://example.org/</link><description>none</description></channel></rss>";
        let server = async {
            assert!(
                serve_once(&listener, redirect)
                    .await?
                    .starts_with("GET http://192.168.1.5/rss ")
            );
            assert!(
                serve_once(&listener, done)
                    .await?
                    .starts_with("GET http://192.168.1.5/rss/ ")
            );
            Ok::<_, anyhow::Error>(())
        };
        let client = validate(request(start), proxy, None);
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(server, client)
        })
        .await?;
        served?;
        assert!(result.is_ok(), "{result:?}");
        Ok(())
    }

    #[tokio::test]
    async fn same_host_https_upgrade_can_connect_via_configured_proxy() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
        let redirect =
            "HTTP/1.1 302 Found\r\nLocation: https://192.168.1.5/rss/\r\nConnection: close\r\n\r\n";
        let deny = "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let server = async {
            assert!(
                serve_once(&listener, redirect)
                    .await?
                    .starts_with("GET http://192.168.1.5/rss ")
            );
            assert!(
                serve_once(&listener, deny)
                    .await?
                    .starts_with("CONNECT 192.168.1.5:443 ")
            );
            Ok::<_, anyhow::Error>(())
        };
        let client = validate(request("http://192.168.1.5/rss".into()), proxy, None);
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(server, client)
        })
        .await?;
        served?;
        // The proxy intentionally denies the CONNECT; the redirect guard must
        // not be the reason for failure (the CONNECT request actually arrived).
        assert!(result.is_err());
        assert_ne!(result.err(), Some(Failure::Unsafe));
        Ok(())
    }

    #[test]
    fn redirect_upgrade_is_same_host_only_and_cannot_grant_derived_targets_trust()
    -> anyhow::Result<()> {
        let start = Url::parse("http://192.168.1.5/rss")?;
        let upgraded = Url::parse("https://192.168.1.5/rss/")?;
        assert!(trusted_redirect(&start, &upgraded));
        assert!(check_url_transition(&start, &upgraded).is_ok());
        assert!(check_transition(&start, &upgraded).is_err()); // candidate remains untrusted
        assert!(!trusted_redirect(
            &start,
            &Url::parse("https://192.168.1.6/")?
        ));
        assert!(!trusted_redirect(
            &start,
            &Url::parse("https://192.168.1.5:1234/")?
        ));
        assert!(check_url_transition(&upgraded, &start).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn empty_feed_beats_mislabelled_html() -> anyhow::Result<()> {
        let response = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
            <rss version=\"2.0\"><channel><title>Empty</title><link>https://example.org/</link>\
            <description>No items</description></channel></rss>";
        let Ok((url, Some(feed), choices)) = preview_response(response).await? else {
            anyhow::bail!("empty feed must validate");
        };
        assert!(url.ends_with("/home"));
        assert_eq!(feed.title, "Empty");
        assert!(feed.items.is_empty() && choices.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn bad_port_does_not_hide_a_valid_remote_choice_or_trigger_a_probe() -> anyhow::Result<()>
    {
        let response = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n\
            <!doctype html><html><head><link rel='alternate' type='application/rss+xml' \
            href='https://bad.invalid:0/rss'><link rel='alternate' type='application/rss+xml' \
            href='https://news.invalid/feed#top'></head></html>";
        let Ok((_, None, choices)) = preview_response(response).await? else {
            anyhow::bail!("expected selection");
        };
        assert!(
            matches!(&choices[..], [choice] if !choice.same_origin && choice.url == "https://news.invalid/feed")
        );
        Ok(())
    }

    #[tokio::test]
    async fn http_status_size_and_redirect_errors_are_not_parse_errors() -> anyhow::Result<()> {
        for code in [401, 403, 404, 407, 429, 503] {
            let response = format!("HTTP/1.1 {code} Secret\r\nConnection: close\r\n\r\n");
            assert_eq!(
                preview_response(&response).await?.err(),
                Some(Failure::Http(code))
            );
        }
        let huge = "HTTP/1.1 200 OK\r\nContent-Length: 8388609\r\nConnection: close\r\n\r\n";
        assert_eq!(preview_response(huge).await?.err(), Some(Failure::Limit));
        let redirect = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/private\r\nConnection: close\r\n\r\n";
        assert_eq!(
            preview_response(redirect).await?.err(),
            Some(Failure::Unsafe)
        );
        Ok(())
    }

    #[test]
    fn candidate_origin_must_match_both_pages_and_selected_html_cannot_recurse()
    -> anyhow::Result<()> {
        let base = Url::parse("https://example.org:443/home")?;
        let body = || Body {
            html: true,
            bytes:
                br#"<head><link type="application/atom+xml" rel="alternate" href="/feed"></head>"#
                    .to_vec(),
        };
        assert!(matches!(parse(body(), &base, true), Err(Failure::Invalid)));
        let Ok(Content::Links(links)) = parse(body(), &base, false) else {
            anyhow::bail!("expected a declaration");
        };
        assert!(
            matches!(candidates(links.clone(), &base, &base).as_deref(), Ok([c]) if c.same_origin)
        );
        let original = Url::parse("https://example.org:8443/home")?;
        assert!(
            matches!(candidates(links, &original, &base).as_deref(), Ok([c]) if !c.same_origin)
        );
        Ok(())
    }

    #[tokio::test]
    async fn explicit_choices_cannot_bypass_destination_guards() {
        for target in [
            "http://example.org/feed",
            "https://127.0.0.1/feed",
            "https://[::ffff:127.0.0.1]/feed",
            "https://198.18.1.1/feed",
            "https://user:password@example.org/feed",
        ] {
            let result = validate(
                request(target.into()),
                ProxyConfig::default(),
                Some("https://example.org/".into()),
            )
            .await;
            assert_eq!(result.err(), Some(Failure::Unsafe), "{target}");
        }
    }

    #[tokio::test]
    async fn site_rules_override_bypass_but_not_subscription_proxy() -> anyhow::Result<()> {
        let mut global = ProxyConfig::from_proxy_url("http://127.0.0.1:9000");
        global.no_proxy_list = ".example.org".into();
        global.rules = Some(std::sync::Arc::new(ProxyRuleSet::compile(
            r#"[{"pattern":"feeds.example.org","action":"manual"},
                {"pattern":"feeds.example.org","action":"direct"}]"#,
            &global,
        )));
        let page = Url::parse("https://www.example.org/")?;
        let feed = Url::parse("https://feeds.example.org/rss")?;
        let Ok(page_route) = strict_route("", &global, &page, system_route, Failure::Unknown).await
        else {
            anyhow::bail!("page route");
        };
        assert!(!uses_proxy(&page_route, &page));
        let Ok(feed_route) = strict_route("", &global, &feed, system_route, Failure::Unknown).await
        else {
            anyhow::bail!("feed route");
        };
        assert!(uses_proxy(&feed_route, &feed));
        let Ok(custom) = strict_route(
            ProxyConfig::DIRECT_SENTINEL,
            &global,
            &feed,
            system_route,
            Failure::Unknown,
        )
        .await
        else {
            anyhow::bail!("subscription route");
        };
        assert!(!uses_proxy(&custom, &feed));
        let result = validate(request(feed.into()), global, Some(page.into())).await;
        assert_eq!(result.err(), Some(Failure::Unsafe));
        Ok(())
    }
}
