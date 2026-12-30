//! 目录订阅的本机存储：授权目录、远程凭据与主机密钥，随订阅源在同一事务里生效和回收。
use crate::error::DbError;
use crate::model::RssSourceInfo;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use serde::Deserialize;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Instant;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};
use uuid::Uuid;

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

pub fn is_local(id: &str) -> bool {
    PROVIDERS.contains(&id)
}

pub(crate) const DENIED: &str = "subscription authorization unavailable";
pub(crate) const STORAGE: &str = "subscription storage unavailable";
#[derive(Default)]
pub(crate) struct Store {
    data: OnceLock<PathBuf>,
    key_lock: std::sync::Mutex<()>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) challenges: std::sync::Mutex<std::collections::HashMap<String, Challenge>>,
    pub(crate) changes: tokio::sync::Notify,
    pub(crate) watch_dirs: std::sync::Mutex<std::collections::HashMap<String, Vec<PathBuf>>>,
}
impl Store {
    pub(crate) fn initialize(&self, data: &Path) {
        self.data.get_or_init(|| data.to_owned());
    }
    pub(crate) fn data(&self) -> Result<&Path, String> {
        self.data
            .get()
            .map(PathBuf::as_path)
            .ok_or_else(|| STORAGE.into())
    }
    pub(crate) fn cipher(&self, create: bool) -> Result<XChaCha20Poly1305, String> {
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

/// 首次连接 SFTP 主机时等待用户确认的指纹。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) struct Challenge {
    pub(crate) deadline: Instant,
    pub(crate) session: String,
    pub(crate) revision: String,
    pub(crate) root: String,
    pub(crate) credential: String,
    pub(crate) generation: String,
    pub(crate) fingerprint: String,
}

pub(crate) fn folder_id(url: &str) -> Result<&str, String> {
    let id = url.strip_prefix("folder://").ok_or(DENIED)?;
    Uuid::parse_str(id).map_err(|_| DENIED)?;
    Ok(id)
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub(crate) async fn collect_logins(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
) -> Result<(), DbError> {
    sqlx::query("DELETE FROM subscription_logins WHERE expires<$1 AND NOT EXISTS(SELECT 1 FROM subscription_bindings WHERE credential_ref=subscription_logins.id) AND NOT EXISTS(SELECT 1 FROM subscription_tasks WHERE credential_ref=subscription_logins.id)").bind(now()).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM subscription_trust_drafts WHERE expires<$1")
        .bind(now())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(crate) async fn activate(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    source: &RssSourceInfo,
) -> Result<(), DbError> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if source.provider_id == SFTP {
        let id = Config::parse(&source.provider_config)
            .map_err(DbError::InvalidConfig)?
            .credential_ref
            .ok_or_else(|| DbError::InvalidConfig(DENIED.into()))?;
        activate_host_key(tx, &id, &source.source_id).await?;
    }
    let released = sqlx::query("DELETE FROM subscription_bindings WHERE source_id=$1")
        .bind(&source.source_id)
        .execute(&mut **tx)
        .await?;
    if is_local(&source.provider_id)
        && source.provider_id != FOLDER
        && let Some(id) = Config::parse(&source.provider_config)
            .map_err(DbError::InvalidConfig)?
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
            return Err(DbError::InvalidConfig(DENIED.into()));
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
        let id = folder_id(&source.url).map_err(DbError::InvalidConfig)?;
        let rows=sqlx::query("UPDATE subscription_folders SET owner='', expires=0 WHERE id=$1 AND save_dir=$2 AND (owner='' OR expires>=$3)").bind(id).bind(&source.save_dir).bind(now()).execute(&mut **tx).await?;
        if rows.rows_affected() != 1 {
            return Err(DbError::InvalidConfig(DENIED.into()));
        }
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn activate_host_key(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    id: &str,
    source: &str,
) -> Result<(), DbError> {
    let Some((expected, pin)) = sqlx::query_as::<_, (String, String)>(
        "SELECT expected,fingerprint FROM subscription_host_keys WHERE credential_ref=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        sqlx::query("INSERT INTO subscription_host_keys(credential_ref,generation,expected,fingerprint) VALUES($1,$1,'','')").bind(id).execute(&mut **tx).await?;
        return Ok(());
    };
    if expected.is_empty() {
        return Ok(());
    }
    if let Some(first) = expected.strip_prefix("first:") {
        let current = sqlx::query_scalar::<_, String>(
            "SELECT credential_ref FROM subscription_bindings WHERE source_id=$1",
        )
        .bind(source)
        .fetch_optional(&mut **tx)
        .await?;
        let baseline = sqlx::query_as::<_, (String, String)>(
            "SELECT source_id,binding FROM subscription_trust_drafts WHERE lineage=$1",
        )
        .bind(first)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((owner, binding)) = baseline else {
            return Err(DbError::InvalidConfig("remoteExpired".into()));
        };
        if (!owner.is_empty() && owner != source)
            || current.as_deref().unwrap_or_default() != binding
        {
            return Err(DbError::InvalidConfig("remoteExpired".into()));
        }
        let committed=sqlx::query("UPDATE subscription_trust_drafts SET committed=$1 WHERE lineage=$2 AND committed='' AND expires>=$3").bind(id).bind(first).bind(now()).execute(&mut **tx).await?;
        if committed.rows_affected() != 1 {
            return Err(DbError::InvalidConfig("remoteExpired".into()));
        }
        sqlx::query("UPDATE subscription_host_keys SET expected='' WHERE credential_ref=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    let current=sqlx::query_scalar::<_,String>("SELECT k.generation FROM subscription_bindings b JOIN subscription_host_keys k ON b.credential_ref=k.credential_ref WHERE b.source_id=$1").bind(source).fetch_optional(&mut **tx).await?;
    if current.as_deref() != Some(expected.as_str()) {
        return Err(DbError::InvalidConfig("remoteExpired".into()));
    }
    // Move every committed alias in the same credential lineage (including outstanding tasks).
    let changed=sqlx::query("UPDATE subscription_host_keys SET generation=$1,fingerprint=$2 WHERE generation=$3 AND expected='' AND EXISTS(SELECT 1 FROM subscription_logins WHERE id=credential_ref AND expires=0)").bind(id).bind(&pin).bind(&expected).execute(&mut **tx).await?;
    if changed.rows_affected() == 0 {
        return Err(DbError::InvalidConfig("remoteExpired".into()));
    }
    sqlx::query("UPDATE subscription_host_keys SET expected='' WHERE credential_ref=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
