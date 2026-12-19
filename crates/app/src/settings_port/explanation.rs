//! A local, single-turn explanation request. Never inherits chat history, tools or cookies.
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use fluxdown_protocol::{ApplicationErrorCode, RpcErrorData};
use fluxdown_ui_settings::PortFuture;
use reqwest::Url;
use serde::Deserialize;
use tokio::sync::oneshot;

use super::AgentSettingsPort;

fn rejected() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
}

fn unavailable() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let octets = v.octets();
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(
                    octets,
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                )
        }
        IpAddr::V6(v) => {
            matches!(v.segments(), [0x2000..=0x3fff, ..])
                && !matches!(
                    v.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

fn endpoint(raw: &str) -> Result<Url, RpcErrorData> {
    let url = Url::parse(raw).map_err(|_| rejected())?;
    if url.scheme() != "https"
        || url.as_str() != raw
        || url.domain().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.len() > 2048
        || url.path() == "/"
    {
        return Err(rejected());
    }
    Ok(url)
}

#[derive(Deserialize)]
struct Response {
    choices: Vec<Choice>,
}
#[derive(Deserialize)]
struct Choice {
    message: Message,
}
#[derive(Deserialize)]
struct Message {
    content: String,
}

async fn send(url: Url, body: Vec<u8>, key: Vec<u8>) -> Result<String, RpcErrorData> {
    let domain = url.domain().ok_or_else(rejected)?;
    let port = url.port_or_known_default().ok_or_else(rejected)?;
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
        .await
        .map_err(|_| unavailable())?
        .collect();
    if addresses.is_empty() || !addresses.iter().all(|a| public(a.ip())) {
        return Err(rejected());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .resolve_to_addrs(domain, &addresses)
        .build()
        .map_err(|_| unavailable())?;
    let token = std::str::from_utf8(&key).map_err(|_| rejected())?;
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(rejected());
    }
    let mut response = client
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len().saturating_add(chunk.len()) > 65536 {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    let response: Response = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    response
        .choices
        .into_iter()
        .next()
        .map(|c| c.message.content)
        .filter(|s| !s.trim().is_empty() && !s.contains(token))
        .ok_or_else(unavailable)
}

impl AgentSettingsPort {
    pub(super) fn explain(
        &self,
        target: String,
        model: String,
        summary: String,
        key: Vec<u8>,
    ) -> PortFuture<String> {
        let (mut sender, receiver) = oneshot::channel();
        self.client.spawn_background(async move {
            let operation = async {
                let url = endpoint(&target)?;
                if model.trim().is_empty() || model.len() > 256 || summary.is_empty() || summary.lines().count() > 64
                    || !summary.lines().all(|s| !s.is_empty() && s.len() <= 48 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) {
                    return Err(rejected());
                }
                let body = serde_json::to_vec(&serde_json::json!({"model":model,"stream":false,"messages":[
                    {"role":"system","content":"Explain these FluxDown diagnostic codes in plain language. Give one safe next step. Distinguish evidence from uncertainty. No links or commands."},
                    {"role":"user","content":summary}
                ]})).map_err(|_| rejected())?;
                if body.len() > 16384 { return Err(rejected()); }
                send(url, body, key).await
            };
            tokio::select! {
                biased;
                () = sender.closed() => (),
                result = tokio::time::timeout(Duration::from_secs(30), operation) => {
                    if sender.send(result.unwrap_or_else(|_| Err(unavailable()))).is_err() {
                        tracing::debug!("diagnostic explanation dismissed");
                    }
                }
            }
        });
        Box::pin(async move { receiver.await.map_err(|_| unavailable())? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_non_public_or_ambiguous_destinations() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "fc00::1",
            "2002::1",
        ] {
            assert!(!public(address.parse().expect("address")), "{address}");
        }
        assert!(public(
            "2606:4700:4700::1111".parse().expect("public address")
        ));
        for url in [
            "http://api.example/v1",
            "https://user@api.example/v1",
            "https://api.example/v1?key=x",
            "https://api.example/v1#x",
            "https://127.0.0.1/v1",
        ] {
            assert!(endpoint(url).is_err());
        }
        assert!(endpoint("https://api.example/v1/chat/completions").is_ok());
    }
}
