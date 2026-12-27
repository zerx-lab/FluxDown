//! Device-local directory subscriptions. Only opaque references cross the feed boundary.
use crate::{
    db::Db,
    drop_input::digest,
    subscription::{SubscriptionFetchFuture, SubscriptionFetchRequest, SubscriptionProvider},
};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};
use uuid::Uuid;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod remote;
mod scan;
#[cfg(test)]
mod tests;
pub(crate) use scan::materialize;

pub const FOLDER: &str = "fluxdown.folder";
pub const FTP: &str = "fluxdown.ftp";
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) const DAV: &str = "fluxdown.dav";
pub(crate) const SFTP: &str = "fluxdown.sftp";
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) const FTPS: &str = "fluxdown.ftps";
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) const PROVIDERS: [&str; 5] = [FOLDER, FTP, DAV, SFTP, FTPS];
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) const PROVIDERS: [&str; 2] = [FOLDER, FTP];

pub(crate) fn remote_url(raw: &str) -> bool {
    raw.split_once("://").is_some_and(|(scheme, _)| {
        ["dav", "davs", "sftp", "ftps"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    })
}

pub(crate) fn directory_child(directory: &str, file: &str, recursive: bool) -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if remote_url(directory) {
        return remote::child(directory, file, recursive);
    }
    crate::ftp_downloader::entry_parent(directory, file, recursive).is_some()
}
pub fn is_local(id: &str) -> bool {
    PROVIDERS.contains(&id)
}
const DENIED: &str = "subscription authorization unavailable";
const STORAGE: &str = "subscription storage unavailable";
#[derive(Default)]
pub(crate) struct Store {
    data: OnceLock<PathBuf>,
    key_lock: std::sync::Mutex<()>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    challenges: std::sync::Mutex<std::collections::HashMap<String, remote::trust::Challenge>>,
    pub(crate) changes: tokio::sync::Notify,
    watch_dirs: std::sync::Mutex<std::collections::HashMap<String, Vec<PathBuf>>>,
}
impl Store {
    pub(crate) fn initialize(&self, data: &Path) {
        self.data.get_or_init(|| data.to_owned());
    }
    fn data(&self) -> Result<&Path, String> {
        self.data
            .get()
            .map(PathBuf::as_path)
            .ok_or_else(|| STORAGE.into())
    }
    fn cipher(&self, create: bool) -> Result<XChaCha20Poly1305, String> {
        use std::io::Write;
        let _guard = self.key_lock.lock().map_err(|_| STORAGE)?;
        let path = self.data()?.join("subscription.key");
        let key = match std::fs::read(&path) {
            Ok(bytes) => <[u8; 32]>::try_from(bytes).map_err(|_| STORAGE)?,
            Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
                let key = rand::random::<[u8; 32]>();
                let mut options = std::fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options.open(path).map_err(|_| STORAGE)?;
                file.write_all(&key)
                    .and_then(|()| file.sync_all())
                    .map_err(|_| STORAGE)?;
                key
            }
            Err(_) => return Err(STORAGE.into()),
        };
        Ok(XChaCha20Poly1305::new((&key).into()))
    }
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Config {
    pub recursive: bool,
    pub allow_bt: bool,
    pub watch: bool,
    pub credential_ref: Option<String>,
}
impl Config {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(raw).map_err(|_| "invalid subscription options".into())
    }
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub id: String,
    pub path: String,
    pub save_dir: String,
    #[serde(skip_serializing)]
    identity: String,
}
impl Folder {
    async fn check(&self, db: &Db) -> Result<String, String> {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        {
            let data = db.subscriptions.data()?.to_owned();
            let folder = self.clone();
            let current = tokio::task::spawn_blocking(move || {
                crate::subscription_folder::identity(
                    Path::new(&folder.path),
                    Path::new(&folder.save_dir),
                    &data,
                )
            })
            .await
            .map_err(|_| DENIED)??;
            if !self.identity.is_empty() && self.identity != current {
                return Err(DENIED.into());
            }
            Ok(current)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _data = db.subscriptions.data()?;
            Err(DENIED.into())
        }
    }
}
fn owner(session: &str) -> Result<String, String> {
    Uuid::parse_str(session).map_err(|_| DENIED)?;
    Ok(digest(session.as_bytes()))
}
fn folder_id(url: &str) -> Result<&str, String> {
    let id = url.strip_prefix("folder://").ok_or(DENIED)?;
    Uuid::parse_str(id).map_err(|_| DENIED)?;
    Ok(id)
}
impl Db {
    pub fn subscription_changes(&self) -> tokio::sync::futures::Notified<'_> {
        self.subscriptions.changes.notified()
    }
    pub async fn subscription_watch_roots(&self) -> Result<Vec<(String, String)>, String> {
        let mut roots = Vec::new();
        for source in self.load_all_rss_sources().await.map_err(|_| STORAGE)? {
            if source.enabled
                && source.provider_id == FOLDER
                && Config::parse(&source.provider_config)?.watch
            {
                match self.folder(folder_id(&source.url)?, "").await {
                    Ok(f) => {
                        if Config::parse(&source.provider_config)?.recursive {
                            let dirs = self.subscriptions.watch_dirs.lock().map_err(|_| STORAGE)?;
                            if let Some(paths) = dirs.get(&f.id) {
                                for path in paths {
                                    if path != Path::new(&f.path)
                                        && let Some(p) = path.to_str()
                                    {
                                        roots.push((source.source_id.clone(), p.to_owned()));
                                    }
                                }
                            }
                        }
                        roots.push((source.source_id, f.path));
                    }
                    Err(_) => tracing::debug!("skipping revoked or unavailable watch root"),
                }
            }
        }
        Ok(roots)
    }
    /// Local offline administration only. No RPC exposes this entry point.
    #[cfg(target_os = "linux")]
    pub async fn administer_subscription_folders(
        &self,
        data: &Path,
        args: &[String],
    ) -> Result<String, String> {
        self.subscriptions.initialize(data);
        match args {
            [action, path, output] if action == "authorize" => {
                let mut folder = Folder {
                    id: Uuid::new_v4().to_string(),
                    path: path.clone(),
                    save_dir: output.clone(),
                    identity: String::new(),
                };
                folder.identity = folder.check(self).await?;
                sqlx::query("INSERT INTO subscription_folders(id,path,save_dir,identity,owner,expires) VALUES($1,$2,$3,$4,'',0)")
                    .bind(&folder.id).bind(path).bind(output).bind(&folder.identity)
                    .execute(self.pool()).await.map_err(|_| STORAGE)?;
                Ok(folder.id)
            }
            [action] if action == "list" => {
                let rows = sqlx::query_as::<_, (String, String, String)>(
                    "SELECT id,path,save_dir FROM subscription_folders WHERE owner='' ORDER BY path,id",
                ).fetch_all(self.pool()).await.map_err(|_| STORAGE)?;
                serde_json::to_string(&rows).map_err(|_| STORAGE.into())
            }
            [action, id] if action == "revoke" => {
                let id = Uuid::parse_str(id).map_err(|_| DENIED)?.to_string();
                let result =
                    sqlx::query("DELETE FROM subscription_folders WHERE id=$1 AND owner=''")
                        .bind(&id)
                        .execute(self.pool())
                        .await
                        .map_err(|_| STORAGE)?;
                if result.rows_affected() != 1 {
                    return Err(DENIED.into());
                }
                Ok(id)
            }
            _ => Err(
                "usage: fluxdownd subscription-folder authorize INPUT OUTPUT | list | revoke UUID"
                    .into(),
            ),
        }
    }

    pub async fn authorize_subscription(
        &self,
        path: String,
        save_dir: String,
        session: &str,
    ) -> Result<Folder, String> {
        let session = owner(session)?;
        let mut f = Folder {
            id: Uuid::new_v4().to_string(),
            path,
            save_dir,
            identity: String::new(),
        };
        f.identity = f.check(self).await?;
        sqlx::query("DELETE FROM subscription_folders WHERE owner <> '' AND expires < $1")
            .bind(now())
            .execute(self.pool())
            .await
            .map_err(|_| STORAGE)?;
        sqlx::query("INSERT INTO subscription_folders(id,path,save_dir,identity,owner,expires) VALUES($1,$2,$3,$4,$5,$6)").bind(&f.id).bind(&f.path).bind(&f.save_dir).bind(&f.identity).bind(session).bind(now()+1800).execute(self.pool()).await.map_err(|_|STORAGE)?;
        Ok(f)
    }
    /// Discard an editor draft without revoking a grant promoted by a concurrent save.
    pub async fn discard_subscription_draft(
        &self,
        id: &str,
        session: &str,
    ) -> Result<bool, String> {
        let result = sqlx::query("DELETE FROM subscription_folders WHERE id=$1 AND owner=$2")
            .bind(id)
            .bind(owner(session)?)
            .execute(self.pool())
            .await
            .map_err(|_| STORAGE)?;
        Ok(result.rows_affected() == 1)
    }
    pub async fn revoke_subscription(&self, id: &str, session: &str) -> Result<bool, String> {
        let result =
            sqlx::query("DELETE FROM subscription_folders WHERE id=$1 AND (owner='' OR owner=$2)")
                .bind(id)
                .bind(owner(session)?)
                .execute(self.pool())
                .await
                .map_err(|_| STORAGE)?;
        self.subscriptions.changes.notify_one();
        Ok(result.rows_affected() == 1)
    }
    pub async fn subscription_folders(&self) -> Result<Vec<Folder>, String> {
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM subscription_folders WHERE owner='' ORDER BY path")
                .fetch_all(self.pool())
                .await
                .map_err(|_| STORAGE)?;
        let mut folders = Vec::new();
        for id in ids {
            match self.folder(&id, "").await {
                Ok(f) => folders.push(f),
                Err(_) => tracing::debug!("unavailable subscription folder omitted"),
            }
        }
        Ok(folders)
    }
    async fn folder(&self, id: &str, session: &str) -> Result<Folder, String> {
        let row = sqlx::query(
            "SELECT path,save_dir,identity,owner,expires FROM subscription_folders WHERE id=$1",
        )
        .bind(id)
        .fetch_one(self.pool())
        .await
        .map_err(|_| DENIED)?;
        let bound: String = row.try_get("owner").map_err(|_| STORAGE)?;
        if !bound.is_empty()
            && (bound != owner(session)?
                || row.try_get::<i64, _>("expires").map_err(|_| STORAGE)? < now())
        {
            return Err(DENIED.into());
        }
        let f = Folder {
            id: id.into(),
            path: row.try_get("path").map_err(|_| STORAGE)?,
            save_dir: row.try_get("save_dir").map_err(|_| STORAGE)?,
            identity: row.try_get("identity").map_err(|_| STORAGE)?,
        };
        f.check(self).await?;
        Ok(f)
    }
    pub async fn check_subscription(
        &self,
        provider: &str,
        url: &str,
        raw: &str,
        save: Option<&str>,
        session: &str,
        source_id: Option<&str>,
    ) -> Result<(), String> {
        if !is_local(provider) {
            return Ok(());
        }
        let cfg = Config::parse(raw)?;
        if provider == FOLDER {
            let f = self.folder(folder_id(url)?, session).await?;
            if cfg.recursive && session.is_empty() {
                let stored: Option<String> = sqlx::query_scalar(
                    "SELECT provider_config FROM rss_sources WHERE id=$1 AND provider_id=$2 AND url=$3"
                ).bind(source_id.ok_or(DENIED)?).bind(FOLDER).bind(url)
                    .fetch_optional(self.pool()).await.map_err(|_| STORAGE)?;
                if !Config::parse(&stored.ok_or(DENIED)?)?.recursive {
                    return Err(DENIED.into());
                }
            }
            if cfg.credential_ref.is_some() || save.is_some_and(|s| s != f.save_dir) {
                return Err(DENIED.into());
            }
        } else {
            if cfg.allow_bt || cfg.watch {
                return Err(DENIED.into());
            }
            check_directory(provider, url)?;
            if provider == SFTP && cfg.credential_ref.is_none() {
                return Err("remoteExpired".into());
            }
            if let Some(id) = cfg.credential_ref {
                self.login(&id, url).await?;
            }
        }
        Ok(())
    }
    pub async fn store_subscription_login(
        &self,
        url: &str,
        user: String,
        password: String,
    ) -> Result<String, String> {
        let scope = credential_scope(url)?;
        if user.is_empty()
            || user.len() + password.len() > 4096
            || user.chars().chain(password.chars()).any(char::is_control)
        {
            return Err(DENIED.into());
        }
        let id = Uuid::new_v4().to_string();
        let aad = format!("{id}:{scope}");
        let store = self.subscriptions.clone();
        let encoded = tokio::task::spawn_blocking(move || {
            let nonce = rand::random::<[u8; 24]>();
            let msg = serde_json::to_vec(&(user, password)).map_err(|_| STORAGE.to_owned())?;
            let sealed = store
                .cipher(true)?
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        aad: aad.as_bytes(),
                        msg: &msg,
                    },
                )
                .map_err(|_| STORAGE.to_owned())?;
            Ok::<_, String>(format!("v2:{}{}", hex::encode(nonce), hex::encode(sealed)))
        })
        .await
        .map_err(|_| STORAGE)??;
        let mut tx = self.pool().begin().await.map_err(|_| STORAGE)?;
        collect_logins(&mut tx).await.map_err(|_| STORAGE)?;
        sqlx::query("INSERT INTO subscription_logins(id,sealed,expires) VALUES($1,$2,$3)")
            .bind(&id)
            .bind(encoded)
            .bind(now() + 1800)
            .execute(&mut *tx)
            .await
            .map_err(|_| STORAGE)?;
        tx.commit().await.map_err(|_| STORAGE)?;
        Ok(id)
    }
    async fn login(&self, id: &str, url: &str) -> Result<(String, String), String> {
        let sealed: String = sqlx::query_scalar(
            "SELECT sealed FROM subscription_logins WHERE id=$1 AND (expires=0 OR expires>=$2)",
        )
        .bind(id)
        .bind(now())
        .fetch_optional(self.pool())
        .await
        .map_err(|_| STORAGE)?
        .ok_or("remoteExpired")?;
        let scope = credential_scope(url)?;
        let encoded = if let Some(value) = sealed.strip_prefix("v2:") {
            value.to_owned()
        } else {
            let roots = if let Some(value) = sealed.strip_prefix("roots:") {
                serde_json::from_str::<std::collections::BTreeMap<String, String>>(value)
                    .map_err(|_| DENIED)?
            } else {
                self.upgrade_ftp_login(id, url, &sealed).await?
            };
            roots
                .get(&digest(scope.as_bytes()))
                .cloned()
                .ok_or(DENIED)?
        };
        let aad = format!("{id}:{scope}");
        let store = self.subscriptions.clone();
        tokio::task::spawn_blocking(move || {
            let bytes = hex::decode(encoded).map_err(|_| DENIED)?;
            let (nonce, msg) = bytes.split_at_checked(24).ok_or(DENIED)?;
            let plain = store
                .cipher(false)?
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        aad: aad.as_bytes(),
                        msg,
                    },
                )
                .map_err(|_| DENIED)?;
            serde_json::from_slice(&plain).map_err(|_| DENIED.into())
        })
        .await
        .map_err(|_| STORAGE)?
    }
    // Older FTP credentials were origin-bound. Only a root already persisted for this
    // reference may be upgraded, never the caller's newly supplied path.
    async fn upgrade_ftp_login(
        &self,
        id: &str,
        url: &str,
        sealed: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, String> {
        let origin = ftp_scope(url)?;
        let roots=sqlx::query_scalar::<_,String>("SELECT s.url FROM rss_sources s JOIN subscription_bindings b ON s.id=b.source_id WHERE b.credential_ref=$1 AND s.provider_id=$2 UNION SELECT directory_url FROM subscription_tasks WHERE credential_ref=$1")
            .bind(id).bind(FTP).fetch_all(self.pool()).await.map_err(|_|STORAGE)?;
        let scopes = roots
            .iter()
            .filter(|s| ftp_scope(s).is_ok_and(|v| v == origin))
            .map(|s| credential_scope(s))
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        if !scopes.contains(&credential_scope(url)?) {
            return Err(DENIED.into());
        }
        let old = hex::decode(sealed).map_err(|_| DENIED)?;
        let store = self.subscriptions.clone();
        let key = id.to_owned();
        let updated = tokio::task::spawn_blocking(move || {
            let cipher = store.cipher(false)?;
            let (nonce, msg) = old.split_at_checked(24).ok_or(DENIED)?;
            let plain = cipher
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        aad: format!("{key}:{origin}").as_bytes(),
                        msg,
                    },
                )
                .map_err(|_| DENIED)?;
            let mut updated = std::collections::BTreeMap::new();
            for scope in scopes {
                let nonce = rand::random::<[u8; 24]>();
                let encoded = cipher
                    .encrypt(
                        XNonce::from_slice(&nonce),
                        Payload {
                            aad: format!("{key}:{scope}").as_bytes(),
                            msg: &plain,
                        },
                    )
                    .map_err(|_| STORAGE)?;
                updated.insert(
                    digest(scope.as_bytes()),
                    format!("{}{}", hex::encode(nonce), hex::encode(encoded)),
                );
            }
            Ok::<_, String>(updated)
        })
        .await
        .map_err(|_| STORAGE)??;
        let result =
            sqlx::query("UPDATE subscription_logins SET sealed=$1 WHERE id=$2 AND sealed=$3")
                .bind(format!(
                    "roots:{}",
                    serde_json::to_string(&updated).map_err(|_| STORAGE)?
                ))
                .bind(id)
                .bind(sealed)
                .execute(self.pool())
                .await
                .map_err(|_| STORAGE)?;
        if result.rows_affected() != 1 {
            let current = sqlx::query_scalar::<_, String>(
                "SELECT sealed FROM subscription_logins WHERE id=$1 AND (expires=0 OR expires>=$2)",
            )
            .bind(id)
            .bind(now())
            .fetch_optional(self.pool())
            .await
            .map_err(|_| STORAGE)?
            .ok_or("remoteExpired")?;
            let roots = current.strip_prefix("roots:").ok_or(DENIED)?;
            return serde_json::from_str(roots).map_err(|_| DENIED.into());
        }
        Ok(updated)
    }
    pub(crate) async fn ftp_task_subscription(
        &self,
        task: &str,
        url: &str,
    ) -> Result<Option<FtpSubscription>, String> {
        let row:Option<(String,String,String,String)>=sqlx::query_as("SELECT credential_ref,original_url,directory_url,version_id FROM subscription_tasks WHERE task_id=$1").bind(task).fetch_optional(self.pool()).await.map_err(|_|STORAGE)?;
        let Some((id, original, directory, version)) = row else {
            return Ok(None);
        };
        if original != url {
            return Err(DENIED.into());
        }
        let login = if id.is_empty() {
            None
        } else {
            Some(self.login(&id, &directory).await?)
        };
        let parent = crate::ftp_downloader::entry_parent(&directory, url, true).ok_or(DENIED)?;
        Ok(Some(FtpSubscription {
            parent,
            version,
            login,
        }))
    }
}

pub(crate) struct FtpSubscription {
    parent: String,
    version: String,
    pub(crate) login: Option<(String, String)>,
}

impl FtpSubscription {
    pub(crate) async fn matches(
        &self,
        url: &str,
        proxy: &crate::proxy_config::ProxyConfig,
    ) -> Result<bool, String> {
        let entries = crate::ftp_downloader::list_directory(
            &self.parent,
            proxy.is_active().then(|| proxy.clone()),
            self.login.clone(),
            false,
        )
        .await?;
        Ok(entries
            .iter()
            .any(|entry| entry.url == url && ftp_version(entry) == self.version))
    }
}
pub(crate) fn ftp_version(f: &crate::ftp_downloader::FtpEntry) -> String {
    digest(format!("{}\0{}\0{}", f.url, f.identity, f.revision).as_bytes())
}
#[cfg(test)]
fn ftp_child(directory: &str, file: &str) -> bool {
    crate::ftp_downloader::entry_parent(directory, file, false).is_some()
}
fn check_directory(provider: &str, url: &str) -> Result<(), String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if remote::provider(url) == Some(provider) {
        return remote::root(url).map(|_| ());
    }
    if provider != FTP {
        return Err(DENIED.into());
    }
    ftp_scope(url).map(|_| ())
}

fn credential_scope(raw: &str) -> Result<String, String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if remote_url(raw) {
        return remote::root(raw);
    }
    ftp_scope(raw)?;
    let mut url = url::Url::parse(raw).map_err(|_| DENIED)?;
    if !url.path().ends_with('/') {
        url.path_segments_mut().map_err(|_| DENIED)?.push("");
    }
    Ok(url.into())
}

fn ftp_scope(raw: &str) -> Result<String, String> {
    let u = url::Url::parse(raw).map_err(|_| DENIED)?;
    if u.scheme() != "ftp"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !u.has_host()
        || raw.chars().any(char::is_control)
    {
        return Err(DENIED.into());
    }
    let parsed = crate::ftp_downloader::parse_ftp_url(raw).map_err(|_| DENIED)?;
    if !parsed
        .host
        .eq_ignore_ascii_case(u.host_str().ok_or(DENIED)?)
        || Some(parsed.port) != u.port_or_known_default()
    {
        return Err(DENIED.into());
    }
    Ok(u.origin().ascii_serialization())
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub(crate) async fn collect_logins(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
) -> Result<(), crate::error::DbError> {
    sqlx::query("DELETE FROM subscription_logins WHERE expires<$1 AND NOT EXISTS(SELECT 1 FROM subscription_bindings WHERE credential_ref=subscription_logins.id) AND NOT EXISTS(SELECT 1 FROM subscription_tasks WHERE credential_ref=subscription_logins.id)").bind(now()).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM subscription_trust_drafts WHERE expires<$1")
        .bind(now())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(crate) async fn activate(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    source: &crate::model::RssSourceInfo,
) -> Result<(), crate::error::DbError> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if source.provider_id == SFTP {
        let id = Config::parse(&source.provider_config)
            .map_err(crate::error::DbError::InvalidConfig)?
            .credential_ref
            .ok_or_else(|| crate::error::DbError::InvalidConfig(DENIED.into()))?;
        remote::activate(tx, &id, &source.source_id).await?;
    }
    let released = sqlx::query("DELETE FROM subscription_bindings WHERE source_id=$1")
        .bind(&source.source_id)
        .execute(&mut **tx)
        .await?;
    if is_local(&source.provider_id)
        && source.provider_id != FOLDER
        && let Some(id) = Config::parse(&source.provider_config)
            .map_err(crate::error::DbError::InvalidConfig)?
            .credential_ref
    {
        let claimed = sqlx::query(
            "UPDATE subscription_logins SET expires=0 WHERE id=$1 AND (expires=0 OR expires>=$2)",
        )
        .bind(&id)
        .bind(now())
        .execute(&mut **tx)
        .await?;
        if claimed.rows_affected() != 1 {
            return Err(crate::error::DbError::InvalidConfig(DENIED.into()));
        }
        sqlx::query("INSERT INTO subscription_bindings(source_id,credential_ref) VALUES($1,$2)")
            .bind(&source.source_id)
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    if released.rows_affected() != 0 {
        collect_logins(tx).await?;
    }
    if source.provider_id == FOLDER {
        let id = folder_id(&source.url).map_err(crate::error::DbError::InvalidConfig)?;
        let rows=sqlx::query("UPDATE subscription_folders SET owner='', expires=0 WHERE id=$1 AND save_dir=$2 AND (owner='' OR expires>=$3)").bind(id).bind(&source.save_dir).bind(now()).execute(&mut **tx).await?;
        if rows.rows_affected() != 1 {
            return Err(crate::error::DbError::InvalidConfig(DENIED.into()));
        }
    }
    Ok(())
}
pub struct FolderBatch {
    pub(crate) manual: bool,
    pub(crate) source: crate::model::RssSourceInfo,
    pub(crate) plans: Vec<crate::rss::RssDownloadPlan>,
    pub(crate) items:
        Result<std::collections::HashMap<String, crate::drop_input::DropItem>, String>,
}
impl std::fmt::Debug for FolderBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderBatch")
            .field("count", &self.plans.len())
            .finish_non_exhaustive()
    }
}
pub(crate) struct LocalProvider(pub &'static str, pub Db);
impl SubscriptionProvider for LocalProvider {
    fn id(&self) -> &str {
        self.0
    }
    fn fetch(&self, req: SubscriptionFetchRequest) -> SubscriptionFetchFuture {
        let db = self.1.clone();
        Box::pin(async move { scan::fetch(&db, req).await })
    }
}
