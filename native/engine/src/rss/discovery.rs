//! Interactive built-in RSS preview only. Every address takes the same route as
//! polling. A declaration found in a page (including one selected by the user) is an
//! untrusted destination: it never reaches a private address. A redirect of the typed
//! address may change domains, but never lead from the public network into a private
//! one. Neither carries another site's credentials along.

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;

use crate::proxy_config::site_route::{route_for, uses_proxy};
use reqwest::cookie::{CookieStore, Jar};
use reqwest::{StatusCode, header, redirect::Policy};
use url::{Host, Url};

use super::{
    FEED_PARSERS, FETCH_TIMEOUT, FeedCandidate, FetchRequest, MAX_FEED_BYTES,
    PreviewFailure as Failure, ProxyConfig, ProxyMode, discovery_html, parse_feed_at, preview,
};
use crate::net_failure::{self, NetFailure};
use crate::subscription::ParsedFeed;
use crate::{auto_proxy, egress};

/// 本机查一次域名的上限。不可信目标查不到就不连接；用户输入的域名查不到仍照常连接，
/// 只是不当作内网。
const UNTRUSTED_LOOKUP: std::time::Duration = std::time::Duration::from_secs(3);

type Lookup = Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send>>;
type Resolver = fn(String, u16) -> Lookup;

type Outcome = (String, Option<ParsedFeed>, Vec<FeedCandidate>);

pub(super) async fn validate(
    request: FetchRequest,
    global: ProxyConfig,
    page: Option<String>,
) -> Result<Outcome, Failure> {
    tokio::time::timeout(FETCH_TIMEOUT, run(request, global, page, lookup))
        .await
        .map_err(|_| Failure::Network(NetFailure::Timeout.code()))?
}

async fn run(
    request: FetchRequest,
    global: ProxyConfig,
    page: Option<String>,
    lookup: Resolver,
) -> Result<Outcome, Failure> {
    let mut url = input_url(&request.url)?;
    let mut selected = page.is_some();
    let original = match page {
        Some(page) => input_url(&page)?,
        None => url.clone(),
    };
    let mut session = Session { request, lookup };
    if selected {
        check_transition(&original, &url)?;
        if original.origin() != url.origin() {
            session.request.cookies.clear();
        }
    }
    loop {
        // Persist the address the user verified, never a redirect's (possibly
        // temporary or signed) target. Only parsing uses the final response URL.
        let trust = if selected {
            Trust::Untrusted
        } else {
            Trust::Entered
        };
        let (base, body) = fetch(&mut session, &global, url.clone(), trust).await?;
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

/// 目的地的来历，决定要不要核对地址；路线都与轮询相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trust {
    /// 用户输入的地址，以及留在同一主机内的跳转：可以是内网。
    Entered,
    /// 网页里声明的地址，或用户输入的地址到过公网后又跳转：不能到内网，换了站点就不带凭据。
    Untrusted,
    /// 用户输入的内网地址跳到了别的主机或端口，中途没有到过公网：可以继续到内网，同样不带
    /// 凭据。值是上一跳实际到达的内网地址。
    Inside(IpAddr),
}

// A redirect of a user-entered URL may continue within its origin or upgrade
// the same host from HTTP to HTTPS and stay `Entered`. This does not confer trust
// on a discovered candidate or on any hop after a cross-origin transition.
fn trusted_redirect(from: &Url, to: &Url) -> bool {
    from.origin() == to.origin()
        || (from.scheme() == "http"
            && to.scheme() == "https"
            && from.host() == to.host()
            && (from.port().is_none() && to.port().is_none()
                || from.port_or_known_default() == to.port_or_known_default()))
}

impl Trust {
    fn inside(self) -> Option<IpAddr> {
        match self {
            Self::Inside(ip) => Some(ip),
            _ => None,
        }
    }

    /// 跟随一次跳转之后的来历。`reached` 是这一跳实际到达的地址；`inside` 表示到目前为止
    /// 每一跳都在内网。用户输入的公网地址跳回同一主机时也要重新核对：同一个域名第二次可能
    /// 解析成内网。
    fn after_redirect(self, trusted: bool, reached: Option<IpAddr>, inside: bool) -> Self {
        match self {
            Self::Entered if trusted && !reached.is_some_and(preview::public_ip) => Self::Entered,
            Self::Entered | Self::Inside(_) => reached
                .filter(|_| inside)
                .map_or(Self::Untrusted, Self::Inside),
            Self::Untrusted => self,
        }
    }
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
    /// 连接不可信目标，或经代理访问用户输入的域名之前，本机查询它的地址。
    lookup: Resolver,
}

impl Session {
    // A domain cookie would otherwise survive a change of port or subdomain.
    // Do not restore either set of credentials on a subsequent return hop.
    fn transition(&mut self, from: &Url, to: &Url, learned: &mut Jar) {
        if from.origin() != to.origin() {
            self.request.cookies.clear();
            *learned = Jar::default();
        }
    }
}

fn lookup(host: String, port: u16) -> Lookup {
    Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
}

enum Hop {
    /// 下一个地址，以及这一跳实际到达的地址（走代理时只在确定是内网或字面地址时才有）。
    Redirect(Url, Option<IpAddr>),
    Final(Body),
}

async fn fetch(
    session: &mut Session,
    global: &ProxyConfig,
    mut url: Url,
    mut trust: Trust,
) -> Result<(Url, Body), Failure> {
    // Only redirects within this fetch may use server-issued credentials.
    // A discovered feed must work without the page visit, just like polling.
    let mut learned = Jar::default();
    // Stays false once any hop was, or may have been, outside the private network.
    let mut inside = true;
    for _ in 0..=5 {
        let proxy = route_for(&session.request.proxy_url, global, &url).await;
        let mut result = attempt(session, &learned, &url, &proxy, trust).await;
        if proxy.mode == ProxyMode::Auto && matches!(result, Err(Failure::Network(_))) {
            let candidates =
                tokio::task::spawn_blocking(move || auto_proxy::resolve_candidates(&proxy))
                    .await
                    .map_err(|_| Failure::Unknown)?;
            for candidate in candidates {
                if !uses_proxy(&candidate.config, &url) {
                    continue;
                }
                result = attempt(session, &learned, &url, &candidate.config, trust).await;
                if !matches!(result, Err(Failure::Network(_))) {
                    break;
                }
            }
        }
        match result? {
            Hop::Final(body) => return Ok((url, body)),
            Hop::Redirect(next, reached) => {
                check_url_transition(&url, &next)?;
                inside &= reached.is_some_and(preview::is_inside);
                trust = trust.after_redirect(trusted_redirect(&url, &next), reached, inside);
                if trust != Trust::Entered {
                    preview::ensure_redirect_host(&next, trust.inside())
                        .map_err(|_| Failure::Unsafe)?;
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

/// 域名在本机的解析结果；查不到或超时返回 `None`。
async fn resolve(url: &Url, host: &str, lookup: Resolver) -> Option<Vec<SocketAddr>> {
    let port = url.port_or_known_default()?;
    tokio::time::timeout(UNTRUSTED_LOOKUP, lookup(host.to_owned(), port))
        .await
        .ok()?
        .ok()
}

/// 走代理时本机看不到实际连接的地址，改用发出请求之前的解析结果：全部在内网才算在内网。
/// 必须先查再请求，收到跳转之后再查，公网域名可以改答内网地址。
fn inside_answer(resolved: &[SocketAddr]) -> Option<IpAddr> {
    if !resolved.iter().all(|to| preview::is_inside(to.ip())) {
        return None;
    }
    // 混有本机地址时按内网主机算，不放行跳回本机。
    resolved
        .iter()
        .map(|to| to.ip().to_canonical())
        .min_by_key(IpAddr::is_loopback)
}

/// 不可信目标不能从公网落到内网；`inside` 是上一跳的内网地址，有值时可以继续到内网。
/// 直连就固定到核对过的地址；走代理时由代理解析，本机先查一遍。查到不允许的地址或本机
/// 查不到都不连接：查不到就无法排除代理会把它解析到内网。TUN 代理的 fake-ip 看不出真实
/// 目标，放行。同时返回走代理时目标所在的内网地址（见 [`inside_answer`]）。
async fn guard_untrusted(
    url: &Url,
    proxied: bool,
    lookup: Resolver,
    inside: Option<IpAddr>,
    builder: reqwest::ClientBuilder,
) -> Result<(reqwest::ClientBuilder, Option<IpAddr>), Failure> {
    // Literal addresses were checked before routing.
    let Some(Host::Domain(host)) = url.host() else {
        return Ok((builder, preview::literal_ip(url)));
    };
    let resolved = resolve(url, host, lookup)
        .await
        .ok_or(Failure::Network(NetFailure::Dns.code()))?;
    let answer = inside_answer(&resolved);
    let allowed = preview::vet_untrusted(resolved, proxied, inside).map_err(|_| Failure::Unsafe)?;
    Ok(if proxied {
        (builder, answer)
    } else {
        (builder.no_proxy().resolve_to_addrs(host, &allowed), None)
    })
}

async fn attempt(
    session: &Session,
    jar: &Jar,
    url: &Url,
    proxy: &ProxyConfig,
    trust: Trust,
) -> Result<Hop, Failure> {
    let direct = ProxyConfig::default();
    let proxied = uses_proxy(proxy, url);
    let config = if proxied {
        // An incomplete manual proxy must not turn into a direct connection.
        if proxy.host.is_empty() || proxy.port == 0 {
            return Err(Failure::Network(NetFailure::Connect.code()));
        }
        proxy
    } else {
        &direct
    };
    let builder = egress::client_builder(config, &session.request.user_agent)
        .map_err(|_| Failure::Unknown)?
        .redirect(Policy::none())
        .referer(false)
        .cookie_store(false);
    // Where a proxied request is headed; a direct one reports its peer instead.
    let (builder, target) = match trust {
        Trust::Entered => {
            let target = match url.host() {
                Some(Host::Domain(host)) if proxied => resolve(url, host, session.lookup)
                    .await
                    .and_then(|resolved| inside_answer(&resolved)),
                _ => preview::literal_ip(url),
            };
            (builder, target)
        }
        Trust::Untrusted | Trust::Inside(_) => {
            guard_untrusted(url, proxied, session.lookup, trust.inside(), builder).await?
        }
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
        // The connected peer, not another lookup: a public name could answer with a
        // private address the second time.
        let reached = if proxied {
            target
        } else {
            response.remote_addr().map(|peer| peer.ip())
        };
        return Ok(Hop::Redirect(next, reached));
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

    /// 网页里选中的订阅经代理预览；`lookup` 是本机对它的解析结果。返回代理收到的请求。
    async fn chosen_feed_via_proxy(
        lookup: Resolver,
        auto: bool,
    ) -> anyhow::Result<(Option<String>, Result<Outcome, Failure>)> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
        if auto {
            proxy.mode = ProxyMode::Auto;
        }
        let feed = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<rss version=\"2.0\"><channel><title>Chosen</title><link>https://example.org/</link><description>none</description></channel></rss>";
        let client = run(
            request("http://feeds.invalid/rss".into()),
            proxy,
            Some("http://www.site.invalid/".into()),
            lookup,
        );
        tokio::pin!(client);
        let serve = serve_once(&listener, feed);
        tokio::pin!(serve);
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::select! {
                result = &mut client => Ok((None, result)),
                served = &mut serve => Ok((Some(served?), client.await)),
            }
        })
        .await?
    }

    #[tokio::test]
    async fn chosen_feed_uses_the_configured_proxy_without_page_credentials() -> anyhow::Result<()>
    {
        fn fake(_: String, _: u16) -> Lookup {
            Box::pin(async { Ok(vec![SocketAddr::from(([198, 18, 0, 7], 80))]) })
        }
        for lookup in [public as Resolver, fake] {
            let (served, result) = chosen_feed_via_proxy(lookup, false).await?;
            let served = served.ok_or_else(|| anyhow::anyhow!("proxy not used: {result:?}"))?;
            assert!(served.starts_with("GET http://feeds.invalid/rss "));
            assert!(!served.to_ascii_lowercase().contains("cookie:"));
            let (saved, feed, _) = result.map_err(|e| anyhow::anyhow!("{e:?}"))?;
            assert_eq!(saved, "http://feeds.invalid/rss");
            assert_eq!(feed.map(|feed| feed.title).as_deref(), Some("Chosen"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn auto_mode_reaches_a_chosen_feed_through_the_proxy_when_direct_fails()
    -> anyhow::Result<()> {
        // Fail the direct attempt at lookup, so the test never leaves this machine.
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn second_time(_: String, _: u16) -> Lookup {
            let first = CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    return Err(std::io::Error::other("no such host"));
                }
                Ok(vec![SocketAddr::from(([1, 1, 1, 1], 80))])
            })
        }
        let (served, result) = chosen_feed_via_proxy(second_time, true).await?;
        assert!(served.is_some_and(|request| request.starts_with("GET http://feeds.invalid/rss ")));
        assert!(result.is_ok(), "{result:?}");
        Ok(())
    }

    #[tokio::test]
    async fn chosen_feed_never_reaches_a_private_address_through_a_proxy() -> anyhow::Result<()> {
        let dns = Failure::Network(NetFailure::Dns.code());
        for (lookup, expected) in [(private as Resolver, Failure::Unsafe), (unknown, dns)] {
            let (served, result) = chosen_feed_via_proxy(lookup, false).await?;
            assert!(served.is_none(), "{served:?}");
            assert_eq!(result.err(), Some(expected));
        }
        Ok(())
    }

    #[tokio::test]
    async fn incomplete_manual_proxy_never_connects_directly() -> anyhow::Result<()> {
        let proxy = ProxyConfig {
            mode: ProxyMode::Manual,
            ..ProxyConfig::default()
        };
        // A direct attempt would fail at DNS instead.
        let result = validate(request("http://feeds.invalid/rss".into()), proxy, None).await;
        assert_eq!(
            result.err(),
            Some(Failure::Network(NetFailure::Connect.code()))
        );
        Ok(())
    }

    const DONE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    fn moved(to: &str) -> String {
        format!(
            "HTTP/1.1 301 Moved\r\nLocation: {to}\r\nSet-Cookie: learned=1\r\nConnection: close\r\n\r\n"
        )
    }

    fn public(_: String, _: u16) -> Lookup {
        Box::pin(async { Ok(vec![SocketAddr::from(([1, 1, 1, 1], 80))]) })
    }

    fn private(_: String, _: u16) -> Lookup {
        Box::pin(async { Ok(vec![SocketAddr::from(([10, 0, 0, 1], 80))]) })
    }

    fn unknown(_: String, _: u16) -> Lookup {
        Box::pin(async { Err(std::io::Error::other("no such host")) })
    }

    #[tokio::test]
    async fn entered_address_may_change_domains_through_a_proxy_without_credentials()
    -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
        let start = Url::parse("http://feeds.invalid/rss")?;
        let mut session = Session {
            request: request(start.to_string()),
            lookup: public,
        };
        let server = async {
            let first = serve_once(&listener, &moved("http://www.feeds.invalid/rss")).await?;
            assert!(first.starts_with("GET http://feeds.invalid/rss "));
            assert!(first.contains("sid=private"));
            let second = serve_once(&listener, DONE).await?;
            assert!(second.starts_with("GET http://www.feeds.invalid/rss "));
            let second = second.to_ascii_lowercase();
            assert!(!second.contains("cookie:") && !second.contains("\r\nauthorization:"));
            Ok::<_, anyhow::Error>(())
        };
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(server, fetch(&mut session, &proxy, start, Trust::Entered))
        })
        .await?;
        served?;
        let (last, _) = result.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(last.as_str(), "http://www.feeds.invalid/rss");
        Ok(())
    }

    #[tokio::test]
    async fn entered_public_address_cannot_be_redirected_into_a_private_network()
    -> anyhow::Result<()> {
        fn private_target(host: String, port: u16) -> Lookup {
            if host == "feeds.invalid" {
                public(host, port)
            } else {
                private(host, port)
            }
        }
        let dns = Failure::Network(NetFailure::Dns.code());
        let cases: [(&str, Resolver, Failure); 5] = [
            ("http://192.168.1.6/rss", public, Failure::Unsafe),
            ("http://[::1]/rss", public, Failure::Unsafe),
            ("http://localhost/rss", super::lookup, Failure::Unsafe),
            ("http://nas.example/rss", private_target, Failure::Unsafe),
            // The proxy might still resolve it to a private address.
            ("http://nas.example/rss", unknown, dns),
        ];
        for (target, lookup, expected) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
            let start = Url::parse("http://feeds.invalid/rss")?;
            let mut session = Session {
                request: request(start.to_string()),
                lookup,
            };
            let response = moved(target);
            let server = async {
                serve_once(&listener, &response).await?;
                // The redirect target must not even be requested from the proxy.
                let extra =
                    tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept());
                anyhow::ensure!(extra.await.is_err(), "followed {target}");
                Ok::<_, anyhow::Error>(())
            };
            let (served, result) =
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    tokio::join!(server, fetch(&mut session, &proxy, start, Trust::Entered))
                })
                .await?;
            served?;
            assert_eq!(result.err(), Some(expected), "{target}");
        }
        Ok(())
    }

    #[test]
    fn redirect_answers_keep_fake_ip_but_never_private_addresses() -> anyhow::Result<()> {
        let fake: std::net::SocketAddr = "198.18.0.7:443".parse()?;
        let public: std::net::SocketAddr = "1.1.1.1:443".parse()?;
        let private: std::net::SocketAddr = "10.0.0.1:443".parse()?;
        for strict in [false, true] {
            assert_eq!(
                preview::vet_untrusted(vec![fake], strict, None)?,
                vec![fake]
            );
            assert_eq!(
                preview::vet_untrusted(vec![public], strict, None)?,
                vec![public]
            );
            assert!(preview::vet_untrusted(vec![private], strict, None).is_err());
            assert!(preview::vet_untrusted(Vec::new(), strict, None).is_err());
        }
        // A direct connection is pinned to the public answer; a proxy may pick either.
        assert_eq!(
            preview::vet_untrusted(vec![private, public], false, None)?,
            vec![public]
        );
        assert!(preview::vet_untrusted(vec![private, public], true, None).is_err());
        // Poisoned DNS adds unroutable Teredo addresses; they are dropped, not fatal.
        let teredo: std::net::SocketAddr = "[2001::1]:443".parse()?;
        assert_eq!(
            preview::vet_untrusted(vec![teredo, public], true, None)?,
            vec![public]
        );
        assert!(preview::vet_untrusted(vec![teredo], true, None).is_err());
        assert!(preview::vet_untrusted(vec![teredo, private, public], true, None).is_err());
        Ok(())
    }

    #[test]
    fn private_redirects_need_a_private_origin_and_never_reach_link_local() -> anyhow::Result<()> {
        let lan: IpAddr = "192.168.1.5".parse()?;
        let loopback: IpAddr = "127.0.0.1".parse()?;
        for (from, target, allowed) in [
            (Some(lan), "https://192.168.1.5:5001/rss", true),
            (Some(lan), "http://10.0.0.8/rss", true),
            (Some(lan), "http://[fd00::8]/rss", true),
            (Some(lan), "http://1.1.1.1/rss", true),
            (Some(lan), "http://127.0.0.1/rss", false),
            (Some(lan), "http://[::ffff:127.0.0.1]/rss", false),
            (Some(lan), "http://169.254.169.254/latest", false),
            (Some(loopback), "http://127.0.0.1:8080/rss", true),
            (None, "http://192.168.1.6/rss", false),
        ] {
            let result = preview::ensure_redirect_host(&Url::parse(target)?, from);
            assert_eq!(result.is_ok(), allowed, "{from:?} -> {target}");
        }
        let nas: SocketAddr = "192.168.1.6:80".parse()?;
        let metadata: SocketAddr = "169.254.169.254:80".parse()?;
        assert_eq!(preview::vet_untrusted(vec![nas], true, Some(lan))?, [nas]);
        assert_eq!(
            preview::vet_untrusted(vec![nas, metadata], false, Some(lan))?,
            [nas]
        );
        assert!(preview::vet_untrusted(vec![nas, metadata], true, Some(lan)).is_err());
        Ok(())
    }

    #[test]
    fn a_public_peer_is_checked_again_even_on_the_same_host() -> anyhow::Result<()> {
        let public: IpAddr = "1.1.1.1".parse()?;
        let lan: IpAddr = "192.168.1.5".parse()?;
        let after =
            |trusted, reached, inside| Trust::Entered.after_redirect(trusted, reached, inside);
        // The name may resolve to a private address the second time.
        assert_eq!(after(true, Some(public), false), Trust::Untrusted);
        assert_eq!(after(true, Some(lan), true), Trust::Entered);
        // Behind a proxy the peer is unknown and polling behaves the same.
        assert_eq!(after(true, None, false), Trust::Entered);
        assert_eq!(after(false, None, false), Trust::Untrusted);
        assert_eq!(after(false, Some(lan), true), Trust::Inside(lan));
        // Private now, but an earlier hop was public.
        assert_eq!(after(false, Some(lan), false), Trust::Untrusted);
        Ok(())
    }

    #[tokio::test]
    async fn entered_private_address_may_move_to_another_private_service_without_credentials()
    -> anyhow::Result<()> {
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let start = Url::parse(&format!("http://{}/rss", first.local_addr()?))?;
        let target = format!("http://{}/rss", second.local_addr()?);
        let mut session = Session {
            request: request(start.to_string()),
            lookup: super::lookup,
        };
        let response = moved(&target);
        let server = async {
            assert!(serve_once(&first, &response).await?.contains("sid=private"));
            let next = serve_once(&second, DONE).await?.to_ascii_lowercase();
            assert!(next.starts_with("get /rss ") && !next.contains("cookie:"));
            Ok::<_, anyhow::Error>(())
        };
        let direct = ProxyConfig::default();
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(server, fetch(&mut session, &direct, start, Trust::Entered))
        })
        .await?;
        served?;
        let (last, _) = result.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(last.as_str(), target);
        Ok(())
    }

    #[tokio::test]
    async fn a_public_hop_ends_access_to_the_private_network() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
        let start = Url::parse("http://192.168.1.5/rss")?;
        let mut session = Session {
            request: request(start.to_string()),
            lookup: super::lookup,
        };
        session.lookup = public;
        let server = async {
            for (path, to) in [
                ("http://192.168.1.5/rss", "http://192.168.1.6/rss"),
                ("http://192.168.1.6/rss", "http://feeds.invalid/rss"),
                ("http://feeds.invalid/rss", "http://192.168.1.7/rss"),
            ] {
                let received = serve_once(&listener, &moved(to)).await?;
                assert!(received.starts_with(&format!("GET {path} ")), "{received}");
            }
            let extra =
                tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept());
            anyhow::ensure!(extra.await.is_err(), "returned to the private network");
            Ok::<_, anyhow::Error>(())
        };
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(server, fetch(&mut session, &proxy, start, Trust::Entered))
        })
        .await?;
        served?;
        assert_eq!(result.err(), Some(Failure::Unsafe));
        Ok(())
    }

    /// 内网域名经代理跳到另一个内网端口或主机，之后的跳转也按内网处理。
    #[tokio::test]
    async fn entered_private_name_may_move_to_another_private_service_through_a_proxy()
    -> anyhow::Result<()> {
        for hops in [
            ["http://nas.invalid:5000/rss", "http://nas.invalid:5001/rss"].as_slice(),
            &["http://nas.invalid:5000/rss", "http://10.0.0.2/rss"],
            &[
                "http://nas.invalid:5000/rss",
                "http://nas.invalid:5001/rss",
                "http://nas.invalid:5001/feed",
                "http://media.invalid/feed",
            ],
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
            let start = Url::parse(hops[0])?;
            let mut session = Session {
                request: request(start.to_string()),
                lookup: private,
            };
            let server = async {
                for (hop, url) in hops.iter().enumerate() {
                    let response = hops.get(hop + 1).map_or(DONE.to_owned(), |to| moved(to));
                    let received = serve_once(&listener, &response).await?;
                    anyhow::ensure!(received.starts_with(&format!("GET {url} ")), "{received}");
                    anyhow::ensure!(received.contains("sid=private") == (hop == 0), "{received}");
                }
                Ok::<_, anyhow::Error>(())
            };
            // A refused redirect leaves the server waiting: report the preview result instead.
            let client = fetch(&mut session, &proxy, start, Trust::Entered);
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::pin!(server, client);
                tokio::select! {
                    result = &mut client => result.map_err(|e| anyhow::anyhow!("{e:?}")),
                    served = &mut server => {
                        served?;
                        client.await.map_err(|e| anyhow::anyhow!("{e:?}"))
                    }
                }
            })
            .await?;
            let (last, _) = result.map_err(|e| e.context(format!("{hops:?}")))?;
            assert_eq!(Some(&last.as_str()), hops.last());
        }
        Ok(())
    }

    /// 公网域名第二次查询改答内网：以发出请求之前的结果为准，仍拒绝；本机查不到时首个请求照常发出。
    #[tokio::test]
    async fn a_proxied_name_is_private_only_if_it_was_before_the_request() -> anyhow::Result<()> {
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn rebinding(host: String, port: u16) -> Lookup {
            if CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                public(host, port)
            } else {
                private(host, port)
            }
        }
        fn mixed(_: String, _: u16) -> Lookup {
            Box::pin(async {
                Ok(vec![
                    SocketAddr::from(([10, 0, 0, 1], 80)),
                    SocketAddr::from(([1, 1, 1, 1], 80)),
                ])
            })
        }
        let dns = Failure::Network(NetFailure::Dns.code());
        for (lookup, target, expected) in [
            (
                rebinding as Resolver,
                "http://feeds.invalid:81/rss",
                Failure::Unsafe,
            ),
            (mixed, "http://10.0.0.2/rss", Failure::Unsafe),
            (unknown, "http://10.0.0.2/rss", Failure::Unsafe),
            (unknown, "http://nas.invalid/rss", dns),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let proxy = ProxyConfig::from_proxy_url(&format!("http://{}", listener.local_addr()?));
            let start = Url::parse("http://feeds.invalid/rss")?;
            let mut session = Session {
                request: request(start.to_string()),
                lookup,
            };
            let response = moved(target);
            let (served, result) =
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    tokio::join!(
                        serve_once(&listener, &response),
                        fetch(&mut session, &proxy, start, Trust::Entered)
                    )
                })
                .await?;
            served?;
            assert_eq!(result.err(), Some(expected), "{target}");
        }
        Ok(())
    }

    #[test]
    fn a_private_answer_must_be_private_throughout() -> anyhow::Result<()> {
        let at = |ip: &str| ip.parse().map(|ip: IpAddr| SocketAddr::new(ip, 80));
        let (lan, loopback) = (at("192.168.1.5")?, at("127.0.0.1")?);
        assert_eq!(inside_answer(&[lan]), Some(lan.ip()));
        assert_eq!(inside_answer(&[loopback]), Some(loopback.ip()));
        // Never lets a name that also answers with this machine redirect back to it.
        assert_eq!(inside_answer(&[loopback, lan]), Some(lan.ip()));
        for other in ["1.1.1.1", "198.18.0.7", "169.254.169.254", "2001::1"] {
            assert_eq!(inside_answer(&[lan, at(other)?]), None, "{other}");
        }
        assert_eq!(inside_answer(&[]), None);
        Ok(())
    }

    #[tokio::test]
    async fn redirect_cookie_replaces_captured_value_only_within_this_origin() -> anyhow::Result<()>
    {
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let start = Url::parse(&format!("http://{}/home", first.local_addr()?))?;
        let other = Url::parse(&format!("http://{}/feed", second.local_addr()?))?;
        let mut session = Session {
            request: request(start.to_string()),
            lookup: super::lookup,
        };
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
        // addresses.
        let client = async {
            let mut jar = Jar::default();
            let Ok(Hop::Redirect(next, _)) =
                attempt(&session, &jar, &start, &proxy, Trust::Entered).await
            else {
                anyhow::bail!("expected a redirect");
            };
            let mut current = start;
            for target in [&next, &other, &next] {
                session.transition(&current, target, &mut jar);
                anyhow::ensure!(matches!(
                    attempt(&session, &jar, target, &proxy, Trust::Entered).await,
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
        let mut session = Session {
            request: request(page.to_string()),
            lookup: super::lookup,
        };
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
                fetch(&mut session, &proxy, page.clone(), Trust::Entered)
                    .await
                    .is_ok()
            );
            let first = fetch(&mut session, &proxy, feed.clone(), Trust::Entered).await;
            assert_eq!(first.err(), Some(Failure::Http(401)));
            let other = Url::parse("https://remote.invalid/")?;
            let mut jar = Jar::default();
            session.transition(&page, &other, &mut jar);
            session.transition(&other, &page, &mut jar);
            let second = fetch(&mut session, &proxy, feed, Trust::Entered).await;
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
        let redirect = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/private\r\nConnection: close\r\n\r\n";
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
        assert!(!uses_proxy(&route_for("", &global, &page).await, &page));
        assert!(uses_proxy(&route_for("", &global, &feed).await, &feed));
        let custom = route_for(ProxyConfig::DIRECT_SENTINEL, &global, &feed).await;
        assert!(!uses_proxy(&custom, &feed));
        Ok(())
    }
}
