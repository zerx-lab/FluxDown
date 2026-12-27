//! HLS 会话只在本次运行内共享。非 Cookie 刷新保留会话，旧代迟到响应不得写入。

use std::borrow::Cow;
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
    normal: Option<Box<Jars>>,
    downgraded: Option<Box<Jars>>,
}

#[derive(Clone, Default)]
pub struct SessionCookies {
    storage: Arc<Mutex<Storage>>,
    generation: u64,
}

impl std::fmt::Debug for SessionCookies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionCookies(..)")
    }
}

impl Storage {
    // HTTP 分片可以维护自己的会话，但不能轮换或删除 HTTPS 清单的凭据。
    fn partition(&mut self, anchor: Option<&Url>, url: &Url) -> &mut Option<Box<Jars>> {
        if url.scheme() == "http" && anchor.is_some_and(|a| a.scheme() == "https") {
            &mut self.downgraded
        } else {
            &mut self.normal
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

    pub(crate) fn record(&self, anchor: Option<&Url>, response: &Response) {
        self.store(anchor, response.url(), response.headers());
    }

    fn store(&self, anchor: Option<&Url>, url: &Url, headers: &HeaderMap) {
        if !headers.contains_key(SET_COOKIE) {
            return;
        }
        let mut storage = self.lock();
        if self.generation != storage.generation {
            return;
        }
        let jars = storage.partition(anchor, url).get_or_insert_default();
        for header in headers.get_all(SET_COOKIE) {
            let Ok(raw) = header.to_str() else { continue };
            let mut parts = raw.split(';');
            let Some((name, _)) = parts.next().and_then(|pair| pair.split_once('=')) else {
                continue;
            };
            let mut marker = format!("{}=1", name.trim());
            let mut valid_scope = true;
            for attribute in parts.map(str::trim) {
                let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                if key.trim().eq_ignore_ascii_case("domain") {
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
                if !key.trim().eq_ignore_ascii_case("max-age")
                    && !key.trim().eq_ignore_ascii_case("expires")
                {
                    marker.push_str("; ");
                    marker.push_str(attribute);
                }
            }
            if !valid_scope {
                continue;
            }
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
        anchor: Option<&Url>,
        url: &Url,
        captured: &'a str,
    ) -> Cow<'a, str> {
        let mut storage = self.lock();
        let Some(jars) = storage.partition(anchor, url).as_deref() else {
            return Cow::Borrowed(captured);
        };
        let live = jars.live.cookies(url);
        let fresh = live
            .as_ref()
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if captured.is_empty() {
            return Cow::Owned(fresh.to_owned());
        }
        let replaced = jars.replaced.cookies(url);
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
            if names.split(';').any(|entry| {
                entry
                    .trim()
                    .split_once('=')
                    .is_some_and(|(key, _)| key == name)
            }) {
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
    fn insecure_segments_cannot_replace_or_expire_https_playlist_credentials() {
        let session = SessionCookies::default();
        let root = Url::parse("https://media.example.test/list.m3u8").unwrap();
        let segment = Url::parse("http://media.example.test/part").unwrap();
        let anchor = Some(&root);
        let mut headers = HeaderMap::new();
        headers.insert(SET_COOKIE, "sid=verified; Path=/".parse().unwrap());
        session.store(anchor, &root, &headers);
        assert_eq!(session.header(anchor, &segment, ""), "");
        headers.insert(SET_COOKIE, "sid=untrusted; Path=/".parse().unwrap());
        session.store(anchor, &segment, &headers);
        assert_eq!(session.header(anchor, &segment, ""), "sid=untrusted");
        assert_eq!(
            session.header(anchor, &root, "sid=captured"),
            "sid=verified"
        );
        headers.insert(SET_COOKIE, "sid=; Max-Age=0; Path=/".parse().unwrap());
        session.store(anchor, &segment, &headers);
        assert_eq!(session.header(anchor, &segment, ""), "");
        assert_eq!(
            session.header(anchor, &root, "sid=captured"),
            "sid=verified"
        );
    }
}
