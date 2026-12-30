//! `flux.fetch` 的调用级 UA 不能交给自动重定向：每一跳都要按实际目标重新选择。

use reqwest::{Method, Request, RequestBuilder, Response, header};
use tokio::time::Instant;
use url::Url;

use super::{
    GuardError, MAX_REDIRECTS, PluginError, REQUEST_TIMEOUT, is_globally_routable_unicast,
};
use crate::credential_scope::{referer_applies, same_origin, secret_header};
use crate::http_request::{is_redirect, redirect_target, rewrites_to_get};
use crate::plugin::call_egress::ResolveUserAgent;

#[derive(Debug)]
pub(super) enum Error {
    Http(reqwest::Error),
    Policy(PluginError),
}

fn check_target(url: &Url, allow_private: bool) -> Result<(), Error> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::Policy(PluginError::InvalidOutput(
            "flux.fetch 仅支持 http/https".into(),
        )));
    }
    // 域名由同一个守卫 client 解析；字面量 IP 会绕过 resolver。
    if !allow_private && let Some(host) = url.host() {
        let ip = match host {
            url::Host::Domain(_) => return Ok(()),
            url::Host::Ipv4(ip) => ip.into(),
            url::Host::Ipv6(ip) => ip.into(),
        };
        if !is_globally_routable_unicast(ip) {
            return Err(Error::Policy(PluginError::Runtime(
                GuardError::BlockedRedirect.to_string(),
            )));
        }
    }
    Ok(())
}

fn redirect(request: &mut Request, next: Url, cross_origin: bool, get: bool) {
    if get {
        *request.method_mut() = Method::GET;
        *request.body_mut() = None;
        for name in [
            header::CONTENT_LENGTH,
            header::CONTENT_TYPE,
            header::CONTENT_LANGUAGE,
            header::CONTENT_LOCATION,
            header::CONTENT_ENCODING,
            header::TRANSFER_ENCODING,
        ] {
            request.headers_mut().remove(name);
        }
    }
    let mut previous = std::mem::replace(request.url_mut(), next);
    if cross_origin {
        // 修改后续跳转的模板，而非仅本跳副本；跳回原站时也不能恢复凭据。
        let remove: Vec<_> = request
            .headers()
            .iter()
            .filter(|(name, value)| {
                value.is_sensitive()
                    || secret_header(name.as_str())
                    || matches!(name.as_str(), "host" | "www-authenticate")
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in remove {
            request.headers_mut().remove(name);
        }
        // 跨源只发送来源站，避免泄漏路径或查询参数中的签名。
        previous.set_path("/");
        previous.set_query(None);
    }
    request.headers_mut().remove(header::REFERER);
    previous.set_fragment(None);
    if referer_applies(previous.as_str(), request.url())
        && previous.set_username("").is_ok()
        && previous.set_password(None).is_ok()
        && let Ok(value) = header::HeaderValue::from_str(previous.as_str())
    {
        request.headers_mut().insert(header::REFERER, value);
    }
}

pub(super) trait RedirectRoute {
    async fn client_for(&mut self, target: &Url) -> Result<reqwest::Client, PluginError>;
}

pub(super) struct Routes<'a> {
    pub bridge: &'a super::EngineBridge,
    pub net: &'a super::BridgeNet,
    pub egress: Option<&'a std::sync::Arc<super::CallEgress>>,
    pub dev: bool,
    pub op: &'a mut Option<crate::plugin::call_egress::NetOp>,
}

impl RedirectRoute for Routes<'_> {
    async fn client_for(&mut self, target: &Url) -> Result<reqwest::Client, PluginError> {
        if let Some(previous) = self.op.take() {
            previous.finish(false);
        }
        let route = self
            .net
            .route(self.egress.map(std::sync::Arc::as_ref), target, self.dev)
            .await?;
        let client = self
            .bridge
            .request_client(&route.proxy, super::RedirectMode::PerHop, self.dev)
            .await?;
        *self.op = self
            .egress
            .map(|egress| super::NetObserver::begin(egress, route.via_fallback));
        Ok(client)
    }
}

pub(super) async fn send(
    rb: RequestBuilder,
    policy: Option<&ResolveUserAgent>,
    allow_private: bool,
    auth_applied: bool,
    mut route: impl RedirectRoute,
) -> Result<Response, Error> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let (mut client, request) = rb.build_split();
    let mut request = request.map_err(Error::Http)?;
    check_target(request.url(), allow_private)?;
    let mut hops = 0;
    loop {
        // 桥接层只构造可重放的内存请求体；按跳添加的 UA 不进入模板。
        let mut outgoing = request
            .try_clone()
            .ok_or_else(|| Error::Policy(PluginError::Runtime("fetch 请求体不可重放".into())))?;
        if let Some(ua) = policy.and_then(|policy| policy.for_url(request.url())) {
            outgoing
                .headers_mut()
                .insert(header::USER_AGENT, ua.clone());
        }
        // reqwest 的请求超时也覆盖最后一跳的响应体读取。
        *outgoing.timeout_mut() = Some(deadline.saturating_duration_since(Instant::now()));
        let response = client.execute(outgoing).await.map_err(Error::Http)?;
        let status = response.status();
        if !is_redirect(status) {
            return Ok(response);
        }
        let Some(next) = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| redirect_target(request.url(), value))
        else {
            return Ok(response);
        };
        hops += 1;
        if hops >= MAX_REDIRECTS {
            return Err(Error::Policy(PluginError::Runtime(
                GuardError::TooManyRedirects.to_string(),
            )));
        }
        let cross_origin = !same_origin(request.url(), &next);
        if auth_applied && cross_origin {
            return Ok(response);
        }
        check_target(&next, allow_private)?;
        // Proxy regex rules also match the path and query on same-origin redirects.
        client = route.client_for(&next).await.map_err(Error::Policy)?;
        let get = rewrites_to_get(status, request.method());
        redirect(&mut request, next, cross_origin, get);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    impl RedirectRoute for reqwest::Client {
        async fn client_for(&mut self, _: &Url) -> Result<reqwest::Client, PluginError> {
            Ok(self.clone())
        }
    }

    async fn send(
        rb: RequestBuilder,
        policy: &ResolveUserAgent,
        allow_private: bool,
        auth_applied: bool,
    ) -> Result<Response, Error> {
        let (client, request) = rb.build_split();
        let rb = RequestBuilder::from_parts(client.clone(), request.unwrap());
        super::send(rb, Some(policy), allow_private, auth_applied, client).await
    }

    async fn fixture() -> (TcpListener, reqwest::Client) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Builtin")
            .resolve("source.test", addr)
            .resolve("cdn.test", addr)
            .resolve("other.test", addr)
            .build()
            .unwrap();
        (listener, client)
    }

    async fn serve(listener: &TcpListener, status: u16, location: &str) -> String {
        let (socket, _) =
            tokio::time::timeout(std::time::Duration::from_secs(2), listener.accept())
                .await
                .expect("missing request")
                .unwrap();
        let mut socket = BufReader::new(socket);
        let mut request = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            request.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        request.push_str(std::str::from_utf8(&body).unwrap());
        let response = format!(
            "HTTP/1.1 {status} Test\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        request
    }

    const SOURCE: &str = "http://source.test/path?signature=private#fragment";

    #[tokio::test]
    async fn reselects_user_agent_but_never_restores_stripped_credentials() {
        let (listener, client) = fixture().await;
        let rules = crate::site_user_agent::Rules::parse(
            r#"[{"domain":"cdn.test","includeSubdomains":false,"userAgent":"Cdn"}]"#,
        )
        .unwrap();
        let policy = ResolveUserAgent::new(SOURCE, "Source", "", rules, None);
        let rb = client
            .get(SOURCE)
            .header("Cookie", "sid=secret")
            .header("Authorization", "Bearer secret")
            .header("X-Api-Key", "secret")
            .header("X-Keep", "yes");
        let server = async {
            let first = serve(&listener, 302, "http://cdn.test/file").await;
            assert!(first.contains("cookie: sid=secret\r\n"));
            assert!(first.contains("user-agent: Source\r\n"));
            let cdn = serve(&listener, 302, "http://other.test/next").await;
            assert!(cdn.contains("referer: http://source.test/\r\n"));
            let other = serve(&listener, 302, "/relative").await;
            let relative = serve(&listener, 302, "http://source.test/final").await;
            let last = serve(&listener, 200, "").await;
            for (hop, ua) in [
                (cdn, "Cdn"),
                (other, "Builtin"),
                (relative, "Builtin"),
                (last, "Source"),
            ] {
                assert_eq!(hop.matches("user-agent:").count(), 1);
                assert!(hop.contains(&format!("user-agent: {ua}\r\n")));
                assert!(hop.contains("x-keep: yes\r\n"));
                assert!(!hop.contains("secret"));
                assert!(!hop.contains("private"));
            }
        };
        let (response, ()) = tokio::join!(send(rb, &policy, false, false), server);
        assert_eq!(response.unwrap().status(), 200);
    }

    #[tokio::test]
    async fn authenticated_redirect_preserves_307_body_and_stops_at_origin_boundary() {
        let (listener, client) = fixture().await;
        let policy = ResolveUserAgent::new(SOURCE, "Source", "", None, None);
        let rb = client
            .post(SOURCE)
            .header("Authorization", "Bearer secret")
            .header("Content-Type", "text/plain")
            .body("payload");
        let server = async {
            serve(&listener, 307, "/retry").await;
            let retry = serve(&listener, 303, "/result").await;
            assert!(retry.starts_with("POST /retry "));
            assert!(retry.ends_with("\r\n\r\npayload"));
            assert!(retry.contains("content-type: text/plain\r\n"));
            assert!(retry.contains("referer: http://source.test/path?signature=private\r\n"));
            let result = serve(&listener, 302, "http://cdn.test/blocked").await;
            assert!(result.starts_with("GET /result "));
            assert!(result.ends_with("\r\n\r\n"));
            assert!(!result.contains("content-type:"));
            assert!(result.contains("authorization: Bearer secret\r\n"));
        };
        let (response, ()) = tokio::join!(send(rb, &policy, false, true), server);
        let response = response.unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(response.url().as_str(), "http://source.test/result");
    }

    #[test]
    fn downgrade_never_forwards_the_previous_referer() {
        let mut request = Request::new(Method::GET, Url::parse("https://source.test/a").unwrap());
        request.headers_mut().insert(
            header::REFERER,
            header::HeaderValue::from_static("https://source.test/private"),
        );
        redirect(&mut request, Url::parse(SOURCE).unwrap(), true, false);
        assert!(!request.headers().contains_key(header::REFERER));
    }

    #[tokio::test]
    async fn redirect_loop_exhausts_the_bridge_limit() {
        let (listener, client) = fixture().await;
        let policy = ResolveUserAgent::new(SOURCE, "", "", None, None);
        let server = async {
            for _ in 0..MAX_REDIRECTS {
                serve(&listener, 302, "/loop").await;
            }
        };
        let (result, ()) = tokio::join!(send(client.get(SOURCE), &policy, false, false), server);
        assert!(matches!(
            result,
            Err(Error::Policy(PluginError::Runtime(message)))
                if message == GuardError::TooManyRedirects.to_string()
        ));
    }

    #[tokio::test]
    async fn redirects_reject_private_literals_and_non_http_schemes() {
        let (listener, client) = fixture().await;
        let policy = ResolveUserAgent::new(SOURCE, "", "", None, None);
        for (target, dev) in [
            ("http://127.0.0.1/", false),
            ("http://[::1]/", false),
            ("file:///etc/hosts", true),
        ] {
            let (result, _) = tokio::join!(
                send(client.get(SOURCE), &policy, dev, false),
                serve(&listener, 302, target)
            );
            assert!(matches!(result, Err(Error::Policy(_))));
        }
        let local = format!("http://{}/dev", listener.local_addr().unwrap());
        let server = async {
            serve(&listener, 302, &local).await;
            serve(&listener, 200, "").await
        };
        let (result, request) =
            tokio::join!(send(client.get(SOURCE), &policy, true, false), server);
        assert_eq!(result.unwrap().status(), 200);
        assert!(request.starts_with("GET /dev "));
    }
}
