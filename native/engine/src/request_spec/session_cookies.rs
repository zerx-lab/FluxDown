//! HLS 会话只属于一个任务，暂停和重试后沿用，不落库。非 Cookie 刷新保留会话，旧代迟到响应不得写入。

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::{HeaderMap, SET_COOKIE};
use reqwest::{Response, Url};

#[derive(Default)]
struct Jars {
    live: Jar,
    // 与实际 Cookie 使用相同作用域但不存值、不过期。服务器清除或轮换会话后，
    // 不能在下一次请求中重新发送已失效的捕获值。
    replaced: Jar,
}

#[derive(Default)]
struct Storage {
    generation: u64,
    // 会话依附的登录 Cookie（捕获的，或插件给出的）；换过就不再沿用服务器下发的值。
    login: Option<String>,
    https: Option<Box<Jars>>,
    // Only ordinary HTTPS-set cookies can be offered to cleartext requests.
    // Keep this separate even for loopback hosts, which cookie stores may treat as secure.
    https_non_secure: Option<Box<Jars>>,
    http: Option<Box<Jars>>,
}

#[derive(Clone, Default)]
pub struct SessionCookies {
    storage: Arc<Mutex<Storage>>,
    // 精确站点凭据独立于共享 Domain 会话。补丁只修改候选快照，旧请求仍读旧 jar。
    scoped: Option<Arc<HashMap<String, Arc<Jars>>>>,
    generation: u64,
}

impl std::fmt::Debug for SessionCookies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionCookies(..)")
    }
}

impl Storage {
    // HTTP 分片可以维护自己的会话，但不能轮换或删除 HTTPS 清单的凭据。
    fn partition(&mut self, url: &Url) -> &mut Option<Box<Jars>> {
        if url.scheme() == "https" {
            &mut self.https
        } else {
            &mut self.http
        }
    }
}

impl SessionCookies {
    fn lock(&self) -> std::sync::MutexGuard<'_, Storage> {
        self.storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn advance(&mut self) {
        let mut storage = self.lock();
        storage.generation += 1;
        let generation = storage.generation;
        drop(storage);
        self.generation = generation;
    }

    pub(crate) fn for_origins(rules: &[super::OriginHeaders]) -> Self {
        let mut session = Self::default();
        session.advance();
        session.scope(rules);
        session
    }

    /// 同一任务再次运行：沿用服务器下发且仍有效的 Cookie，拒绝上次运行的迟到写入。
    /// `login` 是本次运行的登录 Cookie（插件补丁已应用），与上次不同就从空会话开始，
    /// 旧账号的服务器 Cookie 不能盖住新凭据。
    /// 插件指定的精确来源凭据每次运行都重新给出，因此从空会话开始。
    pub(crate) fn resume(mut self, login: &str, rules: &[super::OriginHeaders]) -> Self {
        let mut storage = self.lock();
        storage.generation += 1;
        let generation = storage.generation;
        if storage.login.as_deref() != Some(login) {
            *storage = Storage {
                generation,
                login: Some(login.to_owned()),
                ..Storage::default()
            };
        }
        let Storage {
            https,
            https_non_secure,
            http,
            ..
        } = &mut *storage;
        for jars in [https, https_non_secure, http].into_iter().flatten() {
            // 删除和过期只对当时那次运行有效：重试要能重新发送登录 Cookie。
            jars.replaced = Jar::default();
        }
        drop(storage);
        self.generation = generation;
        self.scope(rules);
        self
    }

    fn scope(&mut self, rules: &[super::OriginHeaders]) {
        self.scoped = None;
        for rule in rules {
            self.reset_origin_cookie(&rule.origin, &rule.headers);
        }
    }

    pub(crate) fn reset_origin_cookie(&mut self, origin: &str, headers: &HashMap<String, String>) {
        // Cookie 的默认作用域不区分端口，插件指定的精确来源必须从首次请求起独立。
        if !headers.keys().any(|key| key.eq_ignore_ascii_case("cookie")) {
            return;
        }
        Arc::make_mut(self.scoped.get_or_insert_default())
            .insert(origin.to_owned(), Arc::default());
    }

    fn scoped_jars(&self, url: &Url) -> Option<&Jars> {
        self.scoped
            .as_ref()?
            .get(&crate::credential_scope::site_key_for_url(url)?)
            .map(Arc::as_ref)
    }

    pub(crate) fn record(&self, response: &Response) {
        self.store(response.url(), response.headers());
    }

    fn store(&self, url: &Url, headers: &HeaderMap) {
        if !headers.contains_key(SET_COOKIE) {
            return;
        }
        let mut storage = self.lock();
        if self.generation != storage.generation {
            return;
        }
        let scoped = self.scoped_jars(url);
        for header in headers.get_all(SET_COOKIE) {
            let Ok(raw) = header.to_str() else { continue };
            let mut parts = raw.split(';');
            let Some((name, _)) = parts.next().and_then(|pair| pair.split_once('=')) else {
                continue;
            };
            let mut marker = format!("{}=1", name.trim());
            let mut valid_scope = true;
            let mut secure = false;
            for attribute in parts.map(str::trim) {
                let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                if key.trim().eq_ignore_ascii_case("domain") {
                    // 空的 Domain 等同未声明：Cookie 仅限本主机。
                    if value.trim().is_empty() {
                        continue;
                    }
                    // Jar 默认不带公共后缀表，不能允许 CDN 写入其它站点的 Cookie。
                    let mut domain = url.clone();
                    if domain
                        .set_host(Some(value.trim().trim_start_matches('.')))
                        .is_err()
                        || !crate::credential_scope::cookies_apply(url, &domain)
                    {
                        valid_scope = false;
                        break;
                    }
                }
                if key.trim().eq_ignore_ascii_case("secure") {
                    secure = true;
                } else if !key.trim().eq_ignore_ascii_case("max-age")
                    && !key.trim().eq_ignore_ascii_case("expires")
                {
                    marker.push_str("; ");
                    marker.push_str(attribute);
                }
            }
            if !valid_scope || (secure && url.scheme() != "https") {
                continue;
            }
            if url.scheme() == "https" && scoped.is_none() {
                let ordinary = storage.https_non_secure.get_or_insert_default();
                if secure {
                    // A Secure rotation of the same name/domain/path must also remove
                    // any previously ordinary value from the cleartext projection.
                    ordinary
                        .live
                        .add_cookie_str(&format!("{marker}; Max-Age=0"), url);
                } else {
                    ordinary.live.add_cookie_str(raw, url);
                }
                ordinary.replaced.add_cookie_str(&marker, url);
            }
            let jars = scoped.unwrap_or_else(|| storage.partition(url).get_or_insert_default());
            if url.scheme() == "https" {
                jars.live.add_cookie_str(&format!("{raw}; Secure"), url);
                marker.push_str("; Secure");
            } else {
                jars.live.add_cookie_str(raw, url);
            }
            jars.replaced.add_cookie_str(&marker, url);
        }
    }

    pub(crate) fn header<'a>(
        &self,
        url: &Url,
        captured: &'a str,
        captured_over_http: bool,
    ) -> Cow<'a, str> {
        let storage = self.lock();
        if let Some(jars) = self.scoped_jars(url) {
            // 精确来源凭据不参与跨源的 HTTP → HTTPS 合并。
            return jars.merge(url, captured, false);
        }
        if url.scheme() != "https" {
            // HTTP may use ordinary HTTPS-issued cookies, then apply its own
            // rotations and tombstones. It still cannot mutate the HTTPS jar.
            let fallback = storage
                .https_non_secure
                .as_deref()
                .map_or(Cow::Borrowed(captured), |jars| {
                    jars.merge(url, captured, false)
                });
            return if let Some(insecure) = storage.http.as_deref() {
                Cow::Owned(insecure.merge(url, fallback.as_ref(), false).into_owned())
            } else {
                fallback
            };
        }
        let Some(insecure) = storage.http.as_deref() else {
            return storage
                .https
                .as_deref()
                .map_or(Cow::Borrowed(captured), |jars| {
                    jars.merge(url, captured, false)
                });
        };

        // HTTP 学得的 Cookie 可以升级发送，但不能替换 HTTPS 捕获值；
        // HTTPS 已轮换或删除的名称（含墓碑）始终优先于 HTTP jar。
        let mut http_url = url.clone();
        // 不让明文响应伪造 Secure 属性：仅使用它在 HTTP 下本可发送的 Cookie。
        let fallback = if http_url.set_scheme("http").is_ok() {
            insecure.merge(&http_url, captured, !captured_over_http)
        } else {
            Cow::Borrowed(captured)
        };
        if let Some(secure) = storage.https.as_deref() {
            Cow::Owned(secure.merge(url, fallback.as_ref(), false).into_owned())
        } else {
            fallback
        }
    }
}

fn has_cookie_name(pairs: &str, name: &str) -> bool {
    pairs.split(';').any(|entry| {
        entry
            .trim()
            .split_once('=')
            .is_some_and(|(key, _)| key.trim() == name)
    })
}

impl Jars {
    fn merge<'a>(&self, url: &Url, captured: &'a str, protect_capture: bool) -> Cow<'a, str> {
        let live = self.live.cookies(url);
        let fresh = live
            .as_ref()
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if captured.is_empty() {
            return Cow::Owned(fresh.to_owned());
        }
        if protect_capture {
            let mut merged = captured.trim_end_matches([';', ' ', '\t']).to_owned();
            for pair in fresh
                .split(';')
                .map(str::trim)
                .filter(|pair| !pair.is_empty())
            {
                let name = pair.split('=').next().unwrap_or_default().trim();
                if !has_cookie_name(captured, name) {
                    if !merged.is_empty() {
                        merged.push_str("; ");
                    }
                    merged.push_str(pair);
                }
            }
            return Cow::Owned(merged);
        }
        let replaced = self.replaced.cookies(url);
        let Some(names) = replaced.as_ref().and_then(|value| value.to_str().ok()) else {
            return crate::credential_scope::merge_cookies(captured, Some(fresh));
        };
        let mut merged = String::with_capacity(captured.len() + fresh.len() + 2);
        for pair in captured
            .split(';')
            .map(str::trim)
            .filter(|pair| !pair.is_empty())
        {
            let name = pair.split('=').next().unwrap_or_default().trim();
            // 恢复后沿用的 Cookie 没有替换标记，也要按名去掉捕获的旧值。
            if has_cookie_name(names, name) || has_cookie_name(fresh, name) {
                continue;
            }
            if !merged.is_empty() {
                merged.push_str("; ");
            }
            merged.push_str(pair);
        }
        if !fresh.is_empty() {
            if !merged.is_empty() {
                merged.push_str("; ");
            }
            merged.push_str(fresh);
        }
        Cow::Owned(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::{HeaderMap, SET_COOKIE, SessionCookies, Url};

    #[test]
    fn resumed_session_resends_the_login_cookie_the_server_had_removed() {
        for scheme in ["https", "http"] {
            let url = Url::parse(&format!("{scheme}://media.example.test/list")).unwrap();
            let segment = Url::parse("http://media.example.test/part").unwrap();
            for removal in ["sid=; Max-Age=0; Path=/", "sid=b; Max-Age=0; Path=/"] {
                let first = SessionCookies::default().resume("sid=a", &[]);
                let mut headers = HeaderMap::new();
                headers.append(SET_COOKIE, removal.parse().unwrap());
                headers.append(SET_COOKIE, "once=1; Path=/".parse().unwrap());
                first.store(&url, &headers);
                // 本次运行内，删除仍然生效。
                assert_eq!(first.header(&url, "sid=a", scheme == "http"), "once=1");

                let second = first.resume("sid=a", &[]);
                for target in [&url, &segment] {
                    assert_eq!(
                        second.header(target, "sid=a", scheme == "http"),
                        "sid=a; once=1",
                        "{scheme} {target}"
                    );
                }
            }
        }
    }

    #[test]
    fn resumed_session_keeps_a_valid_rotation_until_the_login_cookie_changes() {
        let url = Url::parse("https://media.example.test/list").unwrap();
        let first = SessionCookies::default().resume("sid=a", &[]);
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, "sid=a2; Path=/".parse().unwrap());
        first.store(&url, &headers);

        let second = first.clone().resume("sid=a", &[]);
        assert_eq!(second.header(&url, "sid=a", false), "sid=a2");
        let third = second.resume("sid=b", &[]);
        assert_eq!(third.header(&url, "sid=b", false), "sid=b");
        // 上次运行的迟到响应不能写进新会话。
        first.store(&url, &headers);
        assert_eq!(third.header(&url, "sid=b", false), "sid=b");
    }

    #[test]
    fn resumed_session_never_sends_the_captured_value_next_to_its_rotation() {
        for scheme in ["https", "http"] {
            let url = Url::parse(&format!("{scheme}://media.example.test/list")).unwrap();
            let first = SessionCookies::default().resume("sid=a", &[]);
            let mut headers = HeaderMap::new();
            headers.insert(SET_COOKIE, "sid=a2; Path=/".parse().unwrap());
            first.store(&url, &headers);

            let second = first.resume("sid=a", &[]);
            headers.insert(SET_COOKIE, "x=1; Path=/".parse().unwrap());
            second.store(&url, &headers);
            // HTTPS 下发的普通 Cookie 会投影到明文分片，HTTP 学得的也可升级到 HTTPS。
            for target in ["https", "http"] {
                let target = Url::parse(&format!("{target}://media.example.test/part")).unwrap();
                let value = second.header(&target, "sid=a", scheme == "http");
                let mut pairs: Vec<_> = value.split(';').map(str::trim).collect();
                pairs.sort_unstable();
                assert_eq!(pairs, ["sid=a2", "x=1"], "{scheme} -> {target}");
            }
        }
    }

    #[test]
    fn upgrade_fallback_preserves_https_capture_and_tombstones() {
        let session = SessionCookies::default();
        let http = Url::parse("http://media.example.test/list").unwrap();
        let https = Url::parse("https://media.example.test/segment").unwrap();
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, "sid=http; Path=/".parse().unwrap());
        headers.append(SET_COOKIE, "extra=yes; Path=/".parse().unwrap());
        headers.append(
            SET_COOKIE,
            "fake_secure=no; Secure; Path=/".parse().unwrap(),
        );
        session.store(&http, &headers);
        let names = |value: &str| {
            let mut pairs = value
                .split(';')
                .map(|x| x.trim().to_owned())
                .collect::<Vec<_>>();
            pairs.sort_unstable();
            pairs
        };
        assert_eq!(
            names(&session.header(&https, "sid=captured", false)),
            ["extra=yes", "sid=captured"]
        );
        assert_eq!(
            names(&session.header(&https, "sid=captured", true)),
            ["extra=yes", "sid=http"]
        );
        headers.clear();
        headers.insert(SET_COOKIE, "sid=https; Path=/".parse().unwrap());
        session.store(&https, &headers);
        assert_eq!(
            names(&session.header(&https, "", false)),
            ["extra=yes", "sid=https"]
        );
        headers.insert(SET_COOKIE, "sid=; Max-Age=0; Path=/".parse().unwrap());
        session.store(&https, &headers);
        assert_eq!(session.header(&https, "sid=old", true), "extra=yes");
        assert_eq!(
            names(&session.header(&http, "", false)),
            ["extra=yes", "sid=http"]
        );
    }

    #[test]
    fn http_anchor_deletion_does_not_replay_captured_cookie_on_https() {
        let session = SessionCookies::default();
        let http = Url::parse("http://media.example.test/list").unwrap();
        let https = Url::parse("https://media.example.test/segment").unwrap();
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, "sid=; Max-Age=0; Path=/".parse().unwrap());
        headers.append(SET_COOKIE, "extra=yes; Path=/".parse().unwrap());
        session.store(&http, &headers);
        assert_eq!(session.header(&https, "sid=old", true), "extra=yes");
        // HTTP fallback cannot expire an HTTPS anchor's captured cookie;
        // avoid an extra empty cookie pair when joining fresh values.
        assert_eq!(
            session.header(&https, "sid=old; ", false),
            "sid=old; extra=yes"
        );
    }

    #[test]
    fn ordinary_https_cookie_downgrades_but_secure_rotation_and_deletion_do_not_leak() {
        // Cookie stores may treat localhost as secure even over HTTP. Test
        // both that special case and the ordinary remote-host case.
        for host in ["media.example.test", "localhost"] {
            let session = SessionCookies::default();
            let root = Url::parse(&format!("https://{host}/list.m3u8")).unwrap();
            let segment = Url::parse(&format!("http://{host}/part")).unwrap();
            let mut headers = HeaderMap::new();
            headers.append(SET_COOKIE, "sid=ordinary; Path=/".parse().unwrap());
            headers.append(SET_COOKIE, "secret=yes; Secure; Path=/".parse().unwrap());
            session.store(&root, &headers);
            assert_eq!(session.header(&segment, "", false), "sid=ordinary");

            headers.clear();
            headers.append(SET_COOKIE, "sid=secret; Secure; Path=/".parse().unwrap());
            session.store(&root, &headers);
            assert_eq!(session.header(&segment, "", false), "");

            headers.insert(SET_COOKIE, "sid=ordinary; Path=/".parse().unwrap());
            session.store(&root, &headers);
            assert_eq!(session.header(&segment, "", false), "sid=ordinary");
            headers.insert(SET_COOKIE, "sid=; Max-Age=0; Path=/".parse().unwrap());
            session.store(&root, &headers);
            assert_eq!(session.header(&segment, "", false), "");

            headers.insert(SET_COOKIE, "fake=yes; Secure; Path=/".parse().unwrap());
            session.store(&segment, &headers);
            assert_eq!(session.header(&segment, "", false), "");
        }
    }

    #[test]
    fn ordinary_https_cookie_downgrade_respects_domain_and_path() {
        let session = SessionCookies::default();
        let root = Url::parse("https://media.example.test/list.m3u8").unwrap();
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, "host=only; Path=/media".parse().unwrap());
        headers.append(
            SET_COOKIE,
            "site=allowed; Domain=example.test; Path=/media"
                .parse()
                .unwrap(),
        );
        headers.append(
            SET_COOKIE,
            "foreign=no; Domain=evil.test; Path=/".parse().unwrap(),
        );
        session.store(&root, &headers);
        for (url, expected) in [
            (
                "http://media.example.test/media/part",
                &["host=only", "site=allowed"][..],
            ),
            ("http://cdn.example.test/media/part", &["site=allowed"][..]),
            ("http://media.example.test/media-alt/part", &[][..]),
            ("http://evil.test/media/part", &[][..]),
        ] {
            let url = Url::parse(url).unwrap();
            let value = session.header(&url, "", false);
            let mut pairs: Vec<_> = value
                .split(';')
                .map(str::trim)
                .filter(|pair| !pair.is_empty())
                .collect();
            pairs.sort_unstable();
            assert_eq!(pairs, expected, "{url}");
        }
    }

    #[test]
    fn resumed_session_keeps_server_cookies_and_rejects_the_previous_run() {
        let url = Url::parse("https://video.test/live/index.m3u8").unwrap();
        let set = |value: &str| HeaderMap::from_iter([(SET_COOKIE, value.parse().unwrap())]);
        let first = SessionCookies::default().resume("", &[]);
        first.store(&url, &set("sid=one; Path=/"));
        let second = first.clone().resume("", &[]);
        assert_eq!(second.header(&url, "", false), "sid=one");
        first.store(&url, &set("sid=late; Path=/"));
        assert_eq!(second.header(&url, "", false), "sid=one");
        second.store(&url, &set("sid=two; Path=/"));
        assert_eq!(second.header(&url, "", false), "sid=two");
    }

    #[test]
    fn blank_domain_attribute_keeps_the_cookie_host_only() {
        let session = SessionCookies::default();
        let root = Url::parse("https://media.example.test/list.m3u8").unwrap();
        let sibling = Url::parse("https://cdn.example.test/part").unwrap();
        let mut headers = HeaderMap::new();
        headers.append(SET_COOKIE, "sid=new; Domain=; Path=/".parse().unwrap());
        session.store(&root, &headers);
        assert_eq!(session.header(&root, "sid=old", false), "sid=new");
        assert_eq!(session.header(&sibling, "", false), "");
    }

    #[test]
    fn insecure_segments_cannot_replace_or_expire_https_playlist_credentials() {
        let session = SessionCookies::default();
        let root = Url::parse("https://media.example.test/list.m3u8").unwrap();
        let segment = Url::parse("http://media.example.test/part").unwrap();
        let mut headers = HeaderMap::new();
        for verified in [false, true] {
            let expected = if verified {
                headers.insert(SET_COOKIE, "sid=verified; Path=/".parse().unwrap());
                session.store(&root, &headers);
                "sid=verified"
            } else {
                "sid=captured"
            };
            // The prior HTTP deletion stays effective for HTTP, even when HTTPS
            // learns an ordinary cookie with the same name.
            assert_eq!(session.header(&segment, "", false), "");
            headers.insert(SET_COOKIE, "sid=untrusted; Path=/".parse().unwrap());
            session.store(&segment, &headers);
            assert_eq!(session.header(&segment, "", false), "sid=untrusted");
            assert_eq!(session.header(&root, "sid=captured", false), expected);
            headers.insert(SET_COOKIE, "sid=; Max-Age=0; Path=/".parse().unwrap());
            session.store(&segment, &headers);
            assert_eq!(session.header(&segment, "", false), "");
            assert_eq!(session.header(&root, "sid=captured", false), expected);
        }
    }
}
