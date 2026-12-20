//! A test may create a temporary credential, but only saving it changes active trust.
use super::{DENIED, Db, Request, STORAGE, sftp};
use crate::db::DbError;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const EXPIRED: &str = "remoteChallengeExpired";
pub(crate) struct Challenge {
    deadline: Instant,
    session: String,
    revision: String,
    root: String,
    credential: String,
    generation: String,
    fingerprint: String,
}

async fn key(db: &Db, id: &str) -> Result<(String, String), String> {
    Ok(sqlx::query_as::<_, (String, String)>(
        "SELECT generation,fingerprint FROM subscription_host_keys WHERE credential_ref=$1",
    )
    .bind(id)
    .fetch_optional(db.pool())
    .await
    .map_err(|_| STORAGE)?
    .unwrap_or_else(|| (id.to_owned(), String::new())))
}

pub(super) struct Pin {
    db: Db,
    credential: String,
    generation: String,
    pub(super) value: String,
}

impl Pin {
    pub(super) async fn revalidate(&self) -> Result<(), String> {
        let current = fingerprint(&self.db, &self.credential)
            .await?
            .ok_or(EXPIRED)?;
        if current.value != self.value || current.generation != self.generation {
            return Err(EXPIRED.into());
        }
        Ok(())
    }
}

pub(super) async fn fingerprint(db: &Db, id: &str) -> Result<Option<Pin>, String> {
    let row=sqlx::query_as::<_,(String,String,String)>("SELECT k.generation,k.fingerprint,k.expected FROM subscription_host_keys k JOIN subscription_logins l ON l.id=k.credential_ref WHERE k.credential_ref=$1 AND (l.expires=0 OR l.expires>=$2)").bind(id).bind(super::super::now()).fetch_optional(db.pool()).await.map_err(|_|STORAGE)?;
    let Some((generation, value, expected)) = row else {
        return Ok(None);
    };
    if let Some(first)=expected.strip_prefix("first:") {
        let valid = sqlx::query_scalar::<_,String>(
            "SELECT d.lineage FROM subscription_trust_drafts d
             WHERE d.lineage=$1 AND d.committed='' AND d.expires>=$2
             AND (d.source_id='' OR EXISTS (
                SELECT 1 FROM rss_sources s LEFT JOIN subscription_bindings b ON b.source_id=s.id
                WHERE s.id=d.source_id AND COALESCE(b.credential_ref,'')=d.binding
             ))"
        ).bind(first).bind(super::super::now()).fetch_optional(db.pool()).await.map_err(|_|STORAGE)?;
        if valid.is_none(){return Err("remoteExpired".into());}
    } else if !expected.is_empty() && sqlx::query_scalar::<_,String>("SELECT b.source_id FROM subscription_bindings b JOIN subscription_host_keys k ON b.credential_ref=k.credential_ref WHERE k.generation=$1 AND k.expected='' LIMIT 1").bind(expected).fetch_optional(db.pool()).await.map_err(|_|STORAGE)?.is_none(){return Err("remoteExpired".into());}
    Ok((!value.is_empty()).then(|| Pin {
        db: db.clone(),
        credential: id.into(),
        generation,
        value,
    }))
}

pub(crate) async fn activate(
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
        let committed=sqlx::query("UPDATE subscription_trust_drafts SET committed=$1 WHERE lineage=$2 AND committed='' AND expires>=$3").bind(id).bind(first).bind(super::super::now()).execute(&mut **tx).await?;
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

impl Db {
    /// Prepare root-scoped credentials and capture the edited source's binding for first-use trust.
    pub async fn prepare_subscription_login(
        &self,
        url: &str,
        user: String,
        password: String,
        source: &str,
    ) -> Result<String, String> {
        let binding = if source.is_empty() {
            String::new()
        } else {
            sqlx::query_scalar::<_,String>("SELECT COALESCE((SELECT credential_ref FROM subscription_bindings WHERE source_id=$1),'') FROM rss_sources WHERE id=$1").bind(source).fetch_optional(self.pool()).await.map_err(|_|STORAGE)?.ok_or("remoteExpired")?
        };
        let id = self.store_subscription_login(url, user, password).await?;
        sqlx::query("INSERT INTO subscription_trust_drafts(lineage,committed,expires,source_id,binding) VALUES($1,'',$2,$3,$4)").bind(&id).bind(super::super::now()+1800).bind(source).bind(binding).execute(self.pool()).await.map_err(|_|STORAGE)?;
        Ok(id)
    }

    /// Process a credential draft action for an authenticated gateway session.
    pub async fn subscription_credential_action(
        &self,
        session: &str,
        params: &Value,
    ) -> Result<Value, String> {
        if session.is_empty() {
            return Err(DENIED.into());
        }
        let field = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or_default();
        let id = field("credentialRef");
        let action = field("action");
        if action == "discard" {
            sqlx::query("DELETE FROM subscription_logins WHERE id=$1 AND expires>0")
                .bind(id)
                .execute(self.pool())
                .await
                .map_err(|_| STORAGE)?;
            return Ok(json!({"credentialRef":id}));
        }
        let rev = field("revision");
        if rev.is_empty()
            || rev.len() > 128
            || super::provider(field("url")) != Some(super::super::SFTP)
        {
            return Err(DENIED.into());
        }
        let req = self.remote_request(field("url"), id).await?;
        let (generation, old) = key(self, id).await?;
        let pending = &self.subscriptions.challenges;
        let expected = match action {
            "probe" => None,
            "confirm" => {
                let item = pending
                    .lock()
                    .map_err(|_| STORAGE)?
                    .remove(field("challengeId"))
                    .ok_or(EXPIRED)?;
                if item.session != session
                    || item.revision != rev
                    || item.root != req.root
                    || item.credential != id
                    || item.generation != generation
                    || item.deadline <= Instant::now()
                {
                    return Err(EXPIRED.into());
                }
                Some(item.fingerprint)
            }
            _ => return Err(DENIED.into()),
        };
        let (algorithm, pin) = tokio::time::timeout(Duration::from_secs(20), sftp::probe(&req))
            .await
            .map_err(|_| "remoteTimeout")??;
        if let Some(expected) = expected {
            if expected != pin || key(self, id).await?.0 != generation {
                return Err(EXPIRED.into());
            }
            return self.confirm_pin(req, id, &generation, &pin).await;
        }
        if old == pin {
            return Ok(json!({"credentialRef":id}));
        }
        let endpoint = url::Url::parse(&req.root).map_err(|_| DENIED)?;
        let challenge = Uuid::new_v4().to_string();
        let mut cache = pending.lock().map_err(|_| STORAGE)?;
        let now = Instant::now();
        cache.retain(|_, v| v.deadline > now && !(v.credential == id && v.session == session));
        if cache.len() >= 128 {
            return Err("remoteLimit".into());
        }
        cache.insert(
            challenge.clone(),
            Challenge {
                session: session.to_owned(),
                revision: rev.to_owned(),
                root: req.root,
                credential: id.to_owned(),
                generation,
                fingerprint: pin.clone(),
                deadline: now + Duration::from_secs(180),
            },
        );
        Ok(
            json!({"credentialRef":id,"challenge":{"id":challenge,"host":endpoint.host_str(),"port":endpoint.port().unwrap_or(22),"algorithm":algorithm,"fingerprint":pin,"previousFingerprint":old}}),
        )
    }

    async fn confirm_pin(
        &self,
        req: Request,
        id: &str,
        generation: &str,
        pin: &str,
    ) -> Result<Value, String> {
        let (user, password) = req.login.ok_or(DENIED)?;
        let next = self
            .store_subscription_login(&req.root, user, password)
            .await?;
        // Carry an independent first-use CAS lineage even if the original draft is discarded.
        sqlx::query("INSERT INTO subscription_trust_drafts(lineage,committed,expires,source_id,binding) VALUES($1,'',$2,'','') ON CONFLICT(lineage) DO NOTHING").bind(id).bind(super::super::now()+1800).execute(self.pool()).await.map_err(|_|STORAGE)?;
        let changed=sqlx::query("INSERT INTO subscription_host_keys(credential_ref,generation,expected,fingerprint) SELECT $1,$1,CASE WHEN l.expires=0 THEN $2 ELSE COALESCE(NULLIF(k.expected,''),$6) END,$3 FROM subscription_logins l LEFT JOIN subscription_host_keys k ON k.credential_ref=l.id WHERE l.id=$4 AND (l.expires=0 OR l.expires>=$5) AND COALESCE(k.generation,l.id)=$2").bind(&next).bind(generation).bind(pin).bind(id).bind(super::super::now()).bind(format!("first:{id}")).execute(self.pool()).await.map_err(|_|STORAGE)?;
        if changed.rows_affected() != 1 {
            return Err(EXPIRED.into());
        }
        Ok(json!({"credentialRef":next}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rss::model::RssSourceInfo;
    type TestResult = Result<(), Box<dyn std::error::Error>>;

    async fn first_confirmation_cas(db: &Db) -> TestResult {
        let root = "sftp://example.org/pub/";
        for existing in [false, true] {
            let source_id = Uuid::new_v4().to_string();
            let original = db
                .store_subscription_login(root, "old".into(), "old-password".into())
                .await?;
            let mut source = RssSourceInfo {
                source_id: source_id.clone(),
                provider_id: super::super::super::SFTP.into(),
                url: root.into(),
                provider_config: json!({"credentialRef":original}).to_string(),
                ..Default::default()
            };
            if existing {
                db.insert_rss_source(&source).await?;
            }
            let draft = db
                .prepare_subscription_login(
                    root,
                    "new".into(),
                    "new-password".into(),
                    if existing { &source_id } else { "" },
                )
                .await?;
            let req = db.remote_request(root, &draft).await?;
            let first = db.confirm_pin(req, &draft, &draft, "SHA256:first").await?;
            let req = db.remote_request(root, &draft).await?;
            let second = db.confirm_pin(req, &draft, &draft, "SHA256:second").await?;
            let first = first["credentialRef"].as_str().ok_or("first ref")?;
            let second = second["credentialRef"].as_str().ok_or("second ref")?;
            sqlx::query("DELETE FROM subscription_logins WHERE id=$1")
                .bind(&draft)
                .execute(db.pool())
                .await?;
            let competing = if existing {
                let other = db
                    .prepare_subscription_login(
                        root,
                        "other".into(),
                        "other-password".into(),
                        &source_id,
                    )
                    .await?;
                let request = db.remote_request(root, &other).await?;
                let response = db
                    .confirm_pin(request, &other, &other, "SHA256:other")
                    .await?;
                let id = response["credentialRef"].as_str().ok_or("other ref")?;
                Some(fingerprint(db, id).await?.ok_or("other pin")?)
            } else {
                None
            };
            source.provider_config = json!({"credentialRef":first}).to_string();
            if existing {
                db.update_rss_source(&source, None).await?;
            } else {
                db.insert_rss_source(&source).await?;
            }
            assert_eq!(
                fingerprint(db, first).await?.ok_or("committed pin")?.value,
                "SHA256:first"
            );
            if let Some(pin) = competing {
                assert!(matches!(pin.revalidate().await,Err(error) if error=="remoteExpired"));
            }
            source.provider_config = json!({"credentialRef":second}).to_string();
            assert!(db.update_rss_source(&source, None).await.is_err());
            assert!(fingerprint(db, second).await.is_err());
            assert_eq!(db.login(first, root).await?.0, "new");
            db.delete_rss_source(&source_id).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn trust_first_confirmation_sqlite() -> TestResult {
        let temp = tempfile::tempdir()?;
        let db = Db::open(temp.path()).await?;
        db.subscriptions.initialize(temp.path());
        first_confirmation_cas(&db).await?;
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL database"]
    async fn trust_first_confirmation_postgres() -> TestResult {
        let temp = tempfile::tempdir()?;
        let db = Db::connect(&std::env::var("PG_TEST_URL")?).await?;
        db.subscriptions.initialize(temp.path());
        first_confirmation_cas(&db).await?;
        db.close().await;
        Ok(())
    }
}
