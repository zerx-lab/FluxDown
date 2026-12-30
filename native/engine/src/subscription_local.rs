//! Device-local directory subscriptions. Only opaque references cross the feed boundary.
use crate::{
    db::Db,
    file_hash::sha256_hex,
    subscription::{SubscriptionFetchFuture, SubscriptionFetchRequest, SubscriptionProvider},
};
use chacha20poly1305::{
    XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::{collections::HashSet, path::Path};
use uuid::Uuid;

pub(crate) use crate::db::subscriptions::{
    Config, DENIED, PROVIDERS, SFTP, STORAGE, collect_logins, folder_id, now,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use crate::db::subscriptions::{DAV, FTPS};
pub use crate::db::subscriptions::{FOLDER, FTP, is_local};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::url_kind::remote_url;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod remote;
mod scan;
#[cfg(test)]
mod tests;
pub(crate) use scan::{materialize, unsettled};

/// FAT、exFAT 等认不出换盘的磁盘重新接入后，在用户确认之前停止导入。
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
const REMOUNTED: &str = "folderRemounted";

pub(crate) fn directory_child(directory: &str, file: &str, recursive: bool) -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if remote_url(directory) {
        return remote::child(directory, file, recursive);
    }
    crate::ftp_downloader::entry_parent(directory, file, recursive).is_some()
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
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    async fn inspect(&self, db: &Db) -> Result<crate::subscription_folder::GrantTokens, String> {
        let data = db.subscriptions.data()?.to_owned();
        let folder = self.clone();
        tokio::task::spawn_blocking(move || {
            crate::subscription_folder::identities(
                Path::new(&folder.path),
                Path::new(&folder.save_dir),
                &data,
            )
        })
        .await
        .map_err(|_| DENIED)?
    }

    async fn check(&self, db: &Db) -> Result<String, String> {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        {
            let tokens = self.inspect(db).await?;
            let current = tokens.current;
            if self.identity.is_empty() || self.identity == current {
                return Ok(current);
            }
            if tokens.removable {
                // Possibly the same disk, possibly another one: only the user can
                // tell, so nothing is read until `confirm` (see `REMOUNTED`).
                return Err(REMOUNTED.into());
            }
            let Some(legacy) = tokens.legacy.filter(|legacy| self.identity == *legacy) else {
                return Err(DENIED.into());
            };
            // Old grants cannot authorize a different device merely by using
            // the same path. Upgrade only when the full old digest still
            // matches, and only while that persisted grant still exists.
            let upgraded = sqlx::query(
                "UPDATE subscription_folders SET identity=$1 WHERE id=$2 AND identity=$3",
            )
            .bind(&current)
            .bind(&self.id)
            .bind(&legacy)
            .execute(db.pool())
            .await
            .map_err(|_| STORAGE)?;
            if upgraded.rows_affected() != 1 {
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
    Ok(sha256_hex(session.as_bytes()))
}
impl Db {
    pub fn subscription_changes(&self) -> tokio::sync::futures::Notified<'_> {
        self.subscriptions.changes.notified()
    }
    pub async fn subscription_watch_roots(
        &self,
    ) -> Result<(Vec<(String, String)>, HashSet<String>), String> {
        let mut roots = Vec::new();
        let mut unavailable = HashSet::new();
        for source in self.load_all_rss_sources().await.map_err(|_| STORAGE)? {
            if source.enabled
                && source.provider_id == FOLDER
                && Config::parse(&source.provider_config)?.watch
            {
                match self.stored_folder(folder_id(&source.url)?, "").await {
                    Ok(f) => {
                        if f.check(self).await.is_err() {
                            // The persisted authorization still exists but its
                            // directory may not be mounted yet. Retry the watch,
                            // without ever watching an unverified replacement.
                            unavailable.insert(source.source_id);
                            continue;
                        }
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
                    // A revoked grant has no directory to recover.
                    Err(_) => tracing::debug!("skipping revoked watch root"),
                }
            }
        }
        Ok((roots, unavailable))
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
            [action, id] if action == "confirm" => self.confirm_remounted_folder(id).await,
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
                "usage: fluxdownd subscription-folder authorize INPUT OUTPUT | list | confirm UUID | revoke UUID"
                    .into(),
            ),
        }
    }

    /// The user has looked at the remounted disk and wants imports to continue.
    /// Keeps the grant ID, so the subscription and its history stay as they are.
    #[cfg(target_os = "linux")]
    async fn confirm_remounted_folder(&self, id: &str) -> Result<String, String> {
        let id = Uuid::parse_str(id).map_err(|_| DENIED)?.to_string();
        let folder = self.stored_folder(&id, "").await?;
        let tokens = folder.inspect(self).await?;
        // Other filesystems prove their identity themselves: a mismatch there
        // means a different directory, which needs a new grant.
        if !tokens.removable {
            return Err(DENIED.into());
        }
        let updated = sqlx::query(
            "UPDATE subscription_folders SET identity=$1 WHERE id=$2 AND identity=$3 AND owner=''",
        )
        .bind(&tokens.current)
        .bind(&id)
        .bind(&folder.identity)
        .execute(self.pool())
        .await
        .map_err(|_| STORAGE)?;
        if updated.rows_affected() != 1 {
            return Err(DENIED.into());
        }
        self.subscriptions.changes.notify_one();
        Ok(id)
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
        let mut folder = self.stored_folder(id, session).await?;
        folder.identity = folder.check(self).await?;
        Ok(folder)
    }

    // Read ownership and the exact persisted identity separately from the
    // filesystem check; the watcher can distinguish missing/revoked grants.
    async fn stored_folder(&self, id: &str, session: &str) -> Result<Folder, String> {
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
        Ok(Folder {
            id: id.into(),
            path: row.try_get("path").map_err(|_| STORAGE)?,
            save_dir: row.try_get("save_dir").map_err(|_| STORAGE)?,
            identity: row.try_get("identity").map_err(|_| STORAGE)?,
        })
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
                .get(&sha256_hex(scope.as_bytes()))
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
                    sha256_hex(scope.as_bytes()),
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
    ) -> Result<Option<crate::ftp_downloader::FtpSubscription>, String> {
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
        Ok(Some(crate::ftp_downloader::FtpSubscription {
            parent,
            version,
            login,
        }))
    }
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
