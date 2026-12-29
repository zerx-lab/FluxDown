//! Standalone host policy. Only the process environment can grant paths.
mod files;
#[cfg(test)]
mod tests;
mod worker;

use std::path::PathBuf;
use std::sync::Arc;

use crate::actor::{ActorError, ActorOperation, ActorResult, DaemonActorHandle};
use files::{Checked, Grant, Paths};
use fluxdown_engine::Engine;
use fluxdown_engine::bt_file_rule::{KEY, Policy};
use fluxdown_engine::download_manager::drop_folder::{Consent, DropPage, Refusal};
use fluxdown_engine::error::DbError;
use fluxdown_protocol::{
    DropFolderConfigure, DropFolderQuery, DropFolderRejection, DropFolderRetry, DropFolderStatus,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub enum Command {
    Consent,
    Save(Consent),
    // Internal worker-only upgrade after a successful exact legacy inspection.
    UpgradeIdentity {
        expected: String,
        identity: String,
    },
    State {
        target: Option<String>,
        before: Option<i64>,
    },
    Retry {
        target: String,
        directory: String,
        request: DropFolderRetry,
    },
    Page {
        page: DropPage,
        directory: String,
        target: String,
        replacing: Option<String>,
        cancel: CancellationToken,
    },
}

pub enum Reply {
    Consent(Consent),
    State(bool, Vec<Refusal>),
    Retry(Option<String>),
    Codes(Vec<&'static str>),
    Saved,
}

fn db_error(error: DbError) -> ActorError {
    tracing::error!(error=%error,"drop folder database operation failed");
    ActorError::Operation("failed".into())
}

async fn rules_enabled(engine: &Engine) -> Result<bool, ActorError> {
    let raw = engine.db.get_config(KEY).await.map_err(db_error)?;
    Ok(cfg!(feature = "bt")
        && Policy::parse(raw.as_deref().unwrap_or_default()).is_ok_and(|p| p.enabled))
}

async fn require_bt(engine: &Engine) -> Result<(), ActorError> {
    if engine.manager.rejects_new_bt_task("magnet:?", &[]) {
        return Err(ActorError::Conflict("bt_disabled".into()));
    }
    if !rules_enabled(engine).await? {
        return Err(ActorError::Conflict("rules_disabled".into()));
    }
    Ok(())
}

impl Command {
    pub(crate) async fn run(self, engine: &mut Engine, queue: &str) -> Result<Reply, ActorError> {
        match self {
            Self::Consent => engine
                .db
                .drop_consent()
                .await
                .map(Reply::Consent)
                .map_err(db_error),
            Self::Save(c) => {
                if c.bt_enabled {
                    require_bt(engine).await?;
                }
                engine.db.store_drop_consent(&c).await.map_err(db_error)?;
                Ok(Reply::Saved)
            }
            Self::UpgradeIdentity { expected, identity } => {
                if !engine
                    .db
                    .upgrade_drop_consent_identity(&expected, &identity)
                    .await
                    .map_err(db_error)?
                {
                    return Err(ActorError::Conflict("conflict".into()));
                }
                Ok(Reply::Saved)
            }
            Self::State { target, before } => {
                let rows = match target {
                    Some(target) => engine
                        .manager
                        .drop_refusals(&target, before)
                        .await
                        .map_err(db_error)?,
                    None => Vec::new(),
                };
                Ok(Reply::State(rules_enabled(engine).await?, rows))
            }
            Self::Retry {
                target,
                directory,
                request,
            } => {
                require_bt(engine).await?;
                if request.revision == 0
                    && let Some(item) = engine
                        .db
                        .drop_conflict(&target, &request.task_id)
                        .await
                        .map_err(db_error)?
                {
                    return Ok(Reply::Retry(Some(item)));
                }
                #[cfg(feature = "bt")]
                if engine
                    .manager
                    .retry_drop_refusal(&target, &directory, &request.task_id, request.revision)
                    .await
                    .map_err(db_error)?
                {
                    return Ok(Reply::Retry(None));
                }
                #[cfg(not(feature = "bt"))]
                let _ = directory;
                Err(ActorError::Conflict("conflict".into()))
            }
            Self::Page {
                page,
                directory,
                target,
                replacing,
                cancel,
            } => {
                if cancel.is_cancelled() {
                    return Err(ActorError::Conflict("conflict".into()));
                }
                engine
                    .manager
                    .import_drop_page(
                        &target,
                        &directory,
                        queue,
                        page,
                        replacing.as_deref(),
                        &cancel,
                    )
                    .await
                    .map(Reply::Codes)
                    .map_err(db_error)
            }
        }
    }
}

async fn call(actor: &DaemonActorHandle, command: Command) -> Checked<Reply> {
    match actor
        .execute(ActorOperation::DropFolder(Box::new(command)))
        .await
    {
        Ok(ActorResult::DropFolder(reply)) => Ok(reply),
        Err(crate::actor::ActorCallError::Operation(ActorError::Conflict(code))) => {
            Err(match code.as_str() {
                "bt_disabled" => "bt_disabled",
                "rules_disabled" => "rules_disabled",
                _ => "conflict",
            })
        }
        _ => Err("failed"),
    }
}

#[derive(Clone)]
pub(crate) struct Controller {
    actor: DaemonActorHandle,
    paths: Option<Arc<Paths>>,
    cancel: CancellationToken,
    session: Arc<Mutex<Session>>,
}

#[derive(Default)]
struct Session {
    consent: Consent,
    worker: Option<worker::Worker>,
    issue: Option<&'static str>,
}

impl Session {
    fn sync_identity(&mut self) {
        if let Some(worker) = &self.worker {
            self.consent.identity = worker.identity();
        }
    }

    async fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.consent.identity = worker.stop().await;
        }
    }
}

impl Controller {
    pub fn new(actor: DaemonActorHandle, data: PathBuf, cancel: CancellationToken) -> Self {
        let paths = std::env::var_os("FLUXDOWN_DROP_FOLDER")
            .zip(std::env::var_os("FLUXDOWN_DROP_OUTPUT"))
            .map(|(input, output)| {
                Arc::new(Paths {
                    input: input.into(),
                    output: output.into(),
                    data,
                })
            });
        Self {
            actor,
            paths,
            cancel,
            session: Arc::default(),
        }
    }

    async fn inspect(&self) -> Checked<Grant> {
        let paths = self.paths.clone().ok_or("unconfigured")?;
        tokio::task::spawn_blocking(move || paths.inspect())
            .await
            .map_err(|_| "failed")?
    }

    pub async fn start(&self) {
        let Some(paths) = &self.paths else { return };
        let mut s = self.session.lock().await;
        match call(&self.actor, Command::Consent).await {
            Ok(Reply::Consent(consent)) => s.consent = consent,
            _ => {
                s.issue = Some("failed");
                return;
            }
        }
        if s.consent.enabled {
            s.worker = Some(self.spawn(paths, &s.consent));
        }
    }

    fn spawn(&self, paths: &Arc<Paths>, consent: &Consent) -> worker::Worker {
        worker::Worker::start(
            self.actor.clone(),
            paths.clone(),
            consent.identity.clone(),
            consent.bt_enabled,
            self.cancel.child_token(),
        )
    }

    pub async fn stop(&self) {
        self.session.lock().await.stop().await;
    }

    pub async fn status(&self, q: DropFolderQuery) -> Checked<DropFolderStatus> {
        let mut s = self.session.lock().await;
        s.sync_identity();
        self.snapshot(&s, q.before).await
    }

    // Bind the displayed authorization to the directory pair, even before first consent.
    // Thirteen hex digits survive JSON's number representation exactly.
    fn generation(consent: &Consent, identity: &str) -> Checked<u64> {
        let digest = fluxdown_engine::file_hash::sha256_hex(
            format!("{}:{identity}", consent.generation).as_bytes(),
        );
        u64::from_str_radix(digest.get(..13).ok_or("failed")?, 16).map_err(|_| "failed")
    }

    async fn snapshot(&self, s: &Session, before: Option<i64>) -> Checked<DropFolderStatus> {
        let mut status = s
            .worker
            .as_ref()
            .map(worker::Worker::status)
            .unwrap_or_default();
        let Some(paths) = &self.paths else {
            status.issue = "unconfigured".into();
            return Ok(status);
        };
        status.available = true;
        status.input = paths.input.to_string_lossy().into_owned();
        status.output = paths.output.to_string_lossy().into_owned();
        status.generation = Self::generation(&s.consent, &s.consent.identity)?;
        status.enabled = s.consent.enabled;
        status.bt_enabled = s.consent.bt_enabled;
        // An unavailable directory hides its ledger, not the independent BT rule state.
        let inspection = match s.issue {
            Some(issue) => Err(issue),
            None => self.inspect().await,
        };
        let target = match inspection {
            Ok(grant) if status.enabled && grant.identity != s.consent.identity => {
                status.issue = "identity".into();
                None
            }
            Ok(grant) => {
                status.generation = Self::generation(&s.consent, &grant.identity)?;
                Some(grant.target)
            }
            Err(issue) => {
                status.issue = issue.into();
                None
            }
        };
        let Reply::State(enabled, mut rows) =
            call(&self.actor, Command::State { target, before }).await?
        else {
            return Err("failed");
        };
        status.rules_enabled = enabled;
        if rows.len() > 20 {
            rows.truncate(20);
            status.next_before = rows.last().map(|r| r.seq);
        }
        status.rejections = rows
            .into_iter()
            .map(|r| DropFolderRejection {
                file: r.label,
                line: r.line,
                task_id: r.task,
                revision: r.revision,
                code: r.code.into(),
            })
            .collect();
        Ok(status)
    }

    pub async fn configure(&self, request: DropFolderConfigure) -> Checked<DropFolderStatus> {
        // Acquire the serial slot before spawning: abandoned queued RPCs cannot pile up.
        let session = self.session.clone().lock_owned().await;
        let controller = self.clone();
        tokio::spawn(async move { controller.apply(session, request).await })
            .await
            .map_err(|_| "failed")?
    }

    async fn apply(
        &self,
        mut s: tokio::sync::OwnedMutexGuard<Session>,
        request: DropFolderConfigure,
    ) -> Checked<DropFolderStatus> {
        let paths = self.paths.as_ref().ok_or("unconfigured")?;
        s.sync_identity();
        if s.issue.is_some() || self.cancel.is_cancelled() {
            return Err("conflict");
        }
        if request.bt_enabled
            && (!request.enabled || (!s.consent.bt_enabled && !request.confirm_bt))
        {
            return Err("bt_disabled");
        }
        let identity = if request.enabled
            && s.consent.enabled
            && s.consent.bt_enabled
            && !request.bt_enabled
        {
            // A narrowing grant may retain its original binding even if the inbox
            // disappeared. Never acquire the replacement directory on revocation.
            s.consent.identity.clone()
        } else if request.enabled {
            let grant = self.inspect().await?;
            if s.consent.enabled && s.consent.identity != grant.identity {
                return Err("identity");
            }
            grant.identity
        } else {
            String::new()
        };
        let displayed = if request.enabled {
            &identity
        } else {
            &s.consent.identity
        };
        if request.generation != Self::generation(&s.consent, displayed)? {
            return Err("conflict");
        }
        let generation = s.consent.generation.checked_add(1).ok_or("failed")?;
        let mut consent = Consent {
            identity,
            generation,
            enabled: request.enabled,
            bt_enabled: request.bt_enabled,
        };
        // Drain any in-flight page before acknowledging a revoked consent.
        // A legacy identity may have been upgraded during this drain; a
        // narrowing grant must keep that upgrade, not revert its binding.
        let previous = s.consent.identity.clone();
        s.stop().await;
        if consent.enabled && consent.identity == previous {
            consent.identity = s.consent.identity.clone();
        }
        let saved = call(&self.actor, Command::Save(consent)).await;
        match call(&self.actor, Command::Consent).await {
            Ok(Reply::Consent(c)) => s.consent = c,
            _ => {
                s.issue = Some("failed");
                return Err("failed");
            }
        }
        if s.consent.enabled {
            s.worker = Some(self.spawn(paths, &s.consent));
        }
        saved?;
        self.snapshot(&s, None).await
    }

    pub async fn rescan(&self) -> Checked<DropFolderStatus> {
        let mut s = self.session.lock().await;
        s.sync_identity();
        s.worker.as_ref().ok_or("conflict")?.rescan();
        self.snapshot(&s, None).await
    }

    pub async fn retry(&self, request: DropFolderRetry) -> Checked<DropFolderStatus> {
        let mut s = self.session.lock().await;
        s.sync_identity();
        let worker = s.worker.as_ref().ok_or("conflict")?;
        if !s.consent.bt_enabled
            || request.generation != Self::generation(&s.consent, &s.consent.identity)?
            || request.task_id.len() > 128
        {
            return Err("conflict");
        }
        let grant = self.inspect().await?;
        if s.consent.identity != grant.identity {
            return Err("identity");
        }
        let prior = request.task_id.clone();
        if let Reply::Retry(Some(item)) = call(
            &self.actor,
            Command::Retry {
                target: grant.target,
                directory: self
                    .paths
                    .as_ref()
                    .ok_or("identity")?
                    .output
                    .to_str()
                    .ok_or("identity")?
                    .into(),
                request,
            },
        )
        .await?
        {
            worker.retry(item, prior)?;
        }
        self.snapshot(&s, None).await
    }
}
