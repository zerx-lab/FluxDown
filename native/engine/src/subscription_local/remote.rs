//! Read-only remote directory operations. Never expose a directory password to a generic task.
use super::{DENIED, Db, STORAGE};
use crate::ftp_downloader::ftp_version;
use crate::proxy_config::site_route::{route_for, uses_proxy};
use crate::proxy_config::{ProxyConfig, ProxyMode};
use crate::{auto_proxy, ftp_downloader::FtpEntry as Entry, job::DownloadParams};
use std::time::Duration;
use url::Url;

mod dav;
mod ftps;
pub(crate) mod output;
mod sftp;
pub(super) mod trust;
mod tunnel;

struct Request {
    root: String,
    proxy: Option<ProxyConfig>,
    login: Option<(String, String)>,
    fingerprint: Option<trust::Pin>,
    auto: Option<Auto>,
}

/// 自动代理模式先直连；连不上时还能换的线路。
enum Auto {
    Unresolved(ProxyConfig),
    Ready(std::vec::IntoIter<ProxyConfig>),
}

impl Request {
    /// 因 `error` 换到下一条线路；不是连接问题或没有线路可换时返回 `false`。
    async fn fail_over(&mut self, error: &str) -> bool {
        if !matches!(
            error,
            "remoteConnection" | "remoteTimeout" | "remoteProxyAuth"
        ) {
            return false;
        }
        let mut rest = match self.auto.take() {
            None => return false,
            Some(Auto::Ready(rest)) => rest,
            Some(Auto::Unresolved(global)) => {
                let found =
                    tokio::task::spawn_blocking(move || auto_proxy::resolve_candidates(&global));
                match found.await {
                    Ok(found) => found
                        .into_iter()
                        .map(|candidate| candidate.config)
                        .collect::<Vec<_>>()
                        .into_iter(),
                    Err(error) => {
                        crate::logger::report_warning("proxy", "join proxy candidates", &error);
                        return false;
                    }
                }
            }
        };
        let Some(proxy) = rest.next() else {
            return false;
        };
        self.proxy = Some(proxy);
        self.auto = Some(Auto::Ready(rest));
        true
    }
}

pub(crate) fn provider(raw: &str) -> Option<&'static str> {
    match raw.split_once("://")?.0.to_ascii_lowercase().as_str() {
        "dav" | "davs" => Some(super::DAV),
        "sftp" => Some(super::SFTP),
        "ftps" => Some(super::FTPS),
        _ => None,
    }
}

fn safe_path(raw: &str) -> bool {
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return false;
    }
    raw.split('/').all(|segment| {
        let mut decoded = Vec::with_capacity(segment.len());
        let mut bytes = segment.bytes();
        while let Some(b) = bytes.next() {
            if b == b'%' {
                let Some(a) = bytes.next().and_then(|v| (v as char).to_digit(16)) else {
                    return false;
                };
                let Some(b) = bytes.next().and_then(|v| (v as char).to_digit(16)) else {
                    return false;
                };
                decoded.push((16 * a + b) as u8);
            } else {
                decoded.push(b);
            }
        }
        std::str::from_utf8(&decoded).is_ok_and(|name| {
            !matches!(name, "." | "..")
                && !name.contains(['/', '\\'])
                && !name.chars().any(char::is_control)
        })
    })
}

pub(super) fn root(raw: &str) -> Result<String, String> {
    let scheme = provider(raw).ok_or(DENIED)?;
    let (_, tail) = raw.split_once("://").ok_or(DENIED)?;
    let (host, path) = tail.split_once('/').unwrap_or((tail, ""));
    if raw.len() > 2048
        || host.contains('@')
        || host.contains('%')
        || host.contains('\\')
        || path.contains("//")
        || !safe_path(path)
        || raw.chars().any(char::is_control)
    {
        return Err(DENIED.into());
    }
    let mut url = Url::parse(raw).map_err(|_| DENIED)?;
    if !url.has_host()
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(DENIED.into());
    }
    let default_port = match scheme {
        super::DAV if url.scheme() == "davs" => 443,
        super::DAV => 80,
        super::SFTP => 22,
        _ => 21,
    };
    if url.port() == Some(default_port) {
        url.set_port(None).map_err(|_| DENIED)?;
    }
    if !url.path().ends_with('/') {
        url.path_segments_mut().map_err(|_| DENIED)?.push("");
    }
    Ok(url.into())
}

pub(crate) fn child(directory: &str, file: &str, recursive: bool) -> bool {
    let Ok(base) = root(directory) else {
        return false;
    };
    let Some(relative) = file.strip_prefix(&base) else {
        return false;
    };
    !relative.is_empty()
        && !relative.ends_with('/')
        && !relative.contains(['?', '#'])
        && !relative.contains("//")
        && !relative.starts_with('/')
        && safe_path(relative)
        && relative.matches('/').count() <= if recursive { 8 } else { 0 }
}

impl Db {
    async fn remote_request(&self, directory: &str, id: &str) -> Result<Request, String> {
        let root = root(directory)?;
        let login = if id.is_empty() {
            None
        } else {
            Some(self.login(id, &root).await?)
        };
        let fingerprint = if provider(&root) == Some(super::SFTP) {
            if login.is_none() {
                return Err(DENIED.into());
            }
            trust::fingerprint(self, id).await?
        } else {
            None
        };
        let config = self.get_all_config().await.map_err(|_| STORAGE)?;
        let global = ProxyConfig::from_config_map(&config);
        let target = match root.split_once("://") {
            Some(("dav", tail)) => format!("http://{tail}"),
            Some(("davs", tail)) => format!("https://{tail}"),
            _ => root.clone(),
        };
        let url = Url::parse(&target).map_err(|_| "remoteUnsafe")?;
        let route = route_for("", &global, &url).await;
        let proxy = uses_proxy(&route, &url).then(|| route.clone());
        Ok(Request {
            root,
            proxy,
            login,
            fingerprint,
            auto: (route.mode == ProxyMode::Auto).then_some(Auto::Unresolved(route)),
        })
    }
}

async fn list(req: &Request, recursive: bool) -> Result<Vec<Entry>, String> {
    let entries = match provider(&req.root) {
        Some(super::DAV) => dav::list(req, recursive).await?,
        Some(super::FTPS) => ftps::list(req, recursive).await?,
        Some(super::SFTP) => sftp::list(req, recursive).await?,
        _ => return Err(DENIED.into()),
    };
    let mut urls = std::collections::HashSet::with_capacity(entries.len());
    for file in &entries {
        if !child(&req.root, &file.url, recursive)
            || !urls.insert(&file.url)
            || file.size < 0
            || file.revision.is_empty()
        {
            return Err("remoteUnsafe".into());
        }
    }
    Ok(entries)
}

pub(super) async fn scan(
    db: &Db,
    directory: &str,
    id: &str,
    recursive: bool,
) -> Result<Vec<Entry>, String> {
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut req = db.remote_request(directory, id).await?;
        loop {
            match list(&req, recursive).await {
                Err(error) if req.fail_over(&error).await => {}
                result => return result,
            }
        }
    })
    .await
    .map_err(|_| "remoteTimeout")?
}

async fn resolve(p: &DownloadParams) -> Result<(Request, Entry), String> {
    let (id,original,directory,version):(String,String,String,String)=sqlx::query_as("SELECT credential_ref,original_url,directory_url,version_id FROM subscription_tasks WHERE task_id=$1").bind(&p.task_id).fetch_optional(p.db.pool()).await.map_err(|_|STORAGE)?.ok_or(DENIED)?;
    if original != p.url || !child(&directory, &original, true) {
        return Err(DENIED.into());
    }
    let mut req = p.db.remote_request(&directory, &id).await?;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match lookup(&req, &original, &version).await {
                Ok(file) => return Ok((req, file)),
                Err(error) if req.fail_over(&error).await => {}
                Err(error) => return Err(error),
            }
        }
    })
    .await
    .map_err(|_| "remoteTimeout")?
}

async fn lookup(req: &Request, original: &str, version: &str) -> Result<Entry, String> {
    let file = match provider(&req.root) {
        Some(super::DAV) => dav::lookup(req, original).await?,
        Some(super::FTPS) => ftps::lookup(req, original).await?,
        Some(super::SFTP) => sftp::lookup(req, original).await?,
        _ => return Err(DENIED.into()),
    };
    if file.url != original || ftp_version(&file) != version {
        return Err("remoteChanged".into());
    }
    Ok(file)
}

async fn transfer(
    req: &Request,
    file: &Entry,
    offset: u64,
    tx: tokio::sync::mpsc::Sender<bytes::Bytes>,
) -> Result<(), String> {
    match provider(&req.root) {
        Some(super::DAV) => dav::transfer(req, file, offset, tx).await,
        Some(super::FTPS) => ftps::transfer(req, file, offset, tx).await,
        Some(super::SFTP) => sftp::transfer(req, file, offset, tx).await,
        _ => Err(DENIED.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Auto, ProxyConfig, ProxyMode, Request, child, root};

    #[tokio::test]
    async fn auto_mode_switches_to_the_proxy_only_after_a_connection_failure() {
        let mut global = ProxyConfig::from_proxy_url("http://127.0.0.1:9");
        global.mode = ProxyMode::Auto;
        let mut req = Request {
            root: "sftp://example.org/".into(),
            proxy: None,
            login: None,
            fingerprint: None,
            auto: Some(Auto::Unresolved(global)),
        };
        for error in ["remoteAuth", "remoteTls", "sftpHostKeyChanged"] {
            assert!(!req.fail_over(error).await);
            assert!(req.proxy.is_none());
        }
        assert!(req.fail_over("remoteConnection").await);
        let proxy = req.proxy.as_ref().unwrap();
        assert!(proxy.mode == ProxyMode::Manual && proxy.port == 9);
        // A detected system proxy may follow; the list is always finite.
        let mut more = 0;
        while req.fail_over("remoteConnection").await {
            more += 1;
        }
        assert!(more <= 1);
    }
    #[test]
    fn canonical_roots_reject_out_of_scope_files() {
        assert_eq!(
            root("sftp://example.org:22/pub").unwrap(),
            "sftp://example.org/pub/"
        );
        for bad in [
            "sftp://u:p@host/pub/",
            "dav://host/%2e%2e/",
            "davs://host/a%2fb",
            "ftps://host:0/",
            "ftps://host/?password=x",
        ] {
            assert!(root(bad).is_err());
        }
        let dir = "sftp://example.org/pub/";
        assert!(child(dir, "sftp://example.org/pub/a/b", true));
        assert!(!child(dir, "sftp://example.org/pub/a/b", false));
        for file in [
            "sftp://example.org/pub/../secret",
            "sftp://example.org/pub/%2e%2e/secret",
            "sftp://example.org/pub2/a",
            "sftp://example.org:222/pub/a",
        ] {
            assert!(!child(dir, file, true));
        }
    }
}
