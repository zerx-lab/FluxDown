use super::files::{Checked, Entry, Grant, Paths, Stamp};
use super::{Command, DaemonActorHandle, DropPage, Reply, call};
use crate::watch_backoff::WatchBackoff;
use fluxdown_engine::drop_input::{DropItem, DropLine};
use fluxdown_protocol::{DropFolderResult, DropFolderStatus};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Wake {
    dirty: Notify,
    full: AtomicBool,
    reserved: AtomicBool,
    broken: AtomicBool,
}

impl Wake {
    // Run a reserved full scan first; retain the directed request for the next round.
    fn begin_round<T>(&self, retry: &mut Option<T>) -> (bool, Option<T>) {
        let full = self.full.swap(false, Ordering::AcqRel);
        let deferred = if self.reserved.swap(false, Ordering::AcqRel) {
            retry.take()
        } else {
            None
        };
        (full, deferred)
    }
}

#[cfg(test)]
#[test]
fn directed_retry_cannot_consume_reserved_full_scan() {
    let wake = Wake::default();
    wake.full.store(true, Ordering::Release);
    wake.reserved.store(true, Ordering::Release);
    let mut request = Some("retry");
    let (full, mut deferred) = wake.begin_round(&mut request);
    assert!(full && request.is_none());
    assert_eq!(wake.begin_round(&mut deferred), (false, None));
    assert_eq!(deferred, Some("retry"));
}

pub(super) struct Worker {
    cancel: CancellationToken,
    task: JoinHandle<()>,
    status: watch::Sender<DropFolderStatus>,
    wake: Arc<Wake>,
    retry: mpsc::Sender<(String, String)>,
    identity: watch::Receiver<String>,
}

impl Worker {
    pub fn start(
        actor: DaemonActorHandle,
        paths: Arc<Paths>,
        identity: String,
        bt: bool,
        cancel: CancellationToken,
    ) -> Self {
        let (status, _) = watch::channel(DropFolderStatus {
            scan_id: 1,
            scanning: true,
            ..Default::default()
        });
        let (retry, rx) = mpsc::channel(1);
        let wake = Arc::new(Wake::default());
        let (identity, binding) = watch::channel(identity);
        let runner = Runner {
            actor,
            paths,
            identity,
            bt,
            cancel: cancel.clone(),
            wake: wake.clone(),
            send: status.clone(),
            cache: HashMap::new(),
        };
        let task = tokio::spawn(runner.run(rx));
        Self {
            cancel,
            task,
            status,
            wake,
            retry,
            identity: binding,
        }
    }
    pub fn identity(&self) -> String {
        self.identity.borrow().clone()
    }

    pub fn status(&self) -> DropFolderStatus {
        let mut value = self.status.borrow().clone();
        if self.task.is_finished() {
            value.scanning = false;
            value.issue = "failed".into();
        }
        value
    }
    pub fn rescan(&self) {
        self.status.send_modify(|state| {
            self.wake.full.store(true, Ordering::Release);
            if !self.wake.reserved.swap(true, Ordering::AcqRel) {
                *state = DropFolderStatus {
                    scan_id: state.scan_id + 1,
                    scanning: true,
                    ..Default::default()
                };
            }
        });
        self.wake.dirty.notify_one();
    }
    pub fn retry(&self, item: String, task: String) -> Checked<()> {
        self.retry.try_send((item, task)).map_err(|_| "conflict")
    }
    pub async fn stop(self) -> String {
        self.cancel.cancel();
        if let Err(error) = self.task.await {
            tracing::error!(%error,"drop folder worker failed");
        }
        self.identity.borrow().clone()
    }
}

struct Runner {
    actor: DaemonActorHandle,
    paths: Arc<Paths>,
    identity: watch::Sender<String>,
    bt: bool,
    cancel: CancellationToken,
    wake: Arc<Wake>,
    send: watch::Sender<DropFolderStatus>,
    cache: HashMap<OsString, (Stamp, Stamp)>,
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Checked<T> + Send + 'static,
) -> Checked<T> {
    tokio::task::spawn_blocking(f).await.map_err(|error| {
        tracing::error!(%error,"drop folder reader failed");
        "failed"
    })?
}

fn watcher(paths: &Paths, wake: Arc<Wake>) -> Checked<RecommendedWatcher> {
    let root = paths.input.clone();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        match result {
            Ok(event) if event.need_rescan() => {
                wake.full.store(true, Ordering::Release);
                wake.broken.store(true, Ordering::Release);
            }
            Ok(event) => match event.kind {
                EventKind::Access(AccessKind::Close(AccessMode::Write)) => {}
                EventKind::Access(_) => return,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
                    if event.paths.contains(&root) =>
                {
                    wake.broken.store(true, Ordering::Release);
                }
                _ => {}
            },
            Err(_) => wake.broken.store(true, Ordering::Release),
        }
        wake.dirty.notify_one();
    })
    .map_err(|_| "watch")?;
    watcher
        .watch(&paths.input, RecursiveMode::NonRecursive)
        .map_err(|_| "watch")?;
    Ok(watcher)
}

impl Runner {
    async fn grant(&self) -> Checked<Grant> {
        let paths = self.paths.clone();
        let grant = blocking(move || paths.inspect()).await?;
        if grant.identity != *self.identity.borrow() {
            return Err("identity");
        }
        Ok(grant)
    }

    async fn grant_for_round(&self) -> Checked<Grant> {
        let paths = self.paths.clone();
        let grant = blocking(move || paths.inspect()).await?;
        let expected = self.identity.borrow().clone();
        if grant.identity == expected {
            return Ok(grant);
        }
        if grant.legacy_identity != expected {
            return Err("identity");
        }
        // Only the exact older descriptor digest can upgrade; if it no longer
        // agrees after a device change, require a new authorization.
        let Reply::Saved = call(
            &self.actor,
            Command::UpgradeIdentity {
                expected,
                identity: grant.identity.clone(),
            },
        )
        .await?
        else {
            return Err("failed");
        };
        self.identity.send_replace(grant.identity.clone());
        Ok(grant)
    }

    async fn run(mut self, mut rx: mpsc::Receiver<(String, String)>) {
        let mut watcher_handle = None;
        let mut watched_mount = None;
        let mut retry = None;
        let mut round = 0;
        // A healthy watcher is entirely event-driven. Only lost/unavailable watches
        // get recovery attempts, including a host started before mount.
        let mut backoff = WatchBackoff::default();
        loop {
            if self.cancel.is_cancelled() {
                break;
            }
            let mut status = DropFolderStatus {
                scanning: true,
                ..Default::default()
            };
            let mut full = false;
            let mut deferred = None;
            self.send.send_modify(|current| {
                (full, deferred) = self.wake.begin_round(&mut retry);
                round = (round + 1).max(current.scan_id);
                status.scan_id = round;
                *current = status.clone();
            });
            let request = retry.take();
            if full {
                backoff.reset();
            }
            if full || self.wake.broken.swap(false, Ordering::AcqRel) {
                watcher_handle = None;
                self.cache.clear();
            }
            let result = match self.grant_for_round().await {
                Ok(grant) => {
                    if watched_mount != Some(grant.watch_identity()) {
                        watcher_handle = None;
                    }
                    if watcher_handle.is_none() {
                        self.cache.clear();
                        let paths = self.paths.clone();
                        let wake = self.wake.clone();
                        match blocking(move || watcher(&paths, wake)).await {
                            Ok(handle) => {
                                watcher_handle = Some(handle);
                                watched_mount = Some(grant.watch_identity());
                            }
                            Err(issue) => status.issue = issue.into(),
                        }
                    }
                    self.scan(Arc::new(grant), &mut status, request).await
                }
                Err(issue) => Err(issue),
            };
            finish_round(result, &mut watcher_handle, &mut status);
            if watcher_handle.is_some() {
                backoff.reset();
            }
            self.send.send_if_modified(|current| {
                if current.scan_id > round {
                    return false;
                }
                *current = status;
                true
            });
            if deferred.is_some() {
                retry = deferred;
                continue;
            }
            tokio::select! {
                biased;
                ()=self.cancel.cancelled()=>break,
                request=rx.recv()=>{let Some(request)=request else {break};retry=Some(request);},
                ()=tokio::time::sleep(backoff.delay()), if watcher_handle.is_none()=>backoff.lengthen(),
                ()=self.wake.dirty.notified()=>{
                    let deadline=Instant::now()+Duration::from_secs(2);
                    loop {
                        if self.wake.full.load(Ordering::Acquire) || Instant::now()>=deadline {break;}
                        tokio::select!{
                            ()=self.cancel.cancelled()=>return,
                            ()=tokio::time::sleep_until(deadline.min(Instant::now()+Duration::from_millis(500)))=>break,
                            ()=self.wake.dirty.notified()=>{},
                        }
                    }
                }
            }
        }
    }

    async fn scan(
        &mut self,
        grant: Arc<Grant>,
        status: &mut DropFolderStatus,
        retry: Option<(String, String)>,
    ) -> Checked<()> {
        let dir = grant.clone();
        let entries = blocking(move || dir.entries()).await?;
        let mut next = HashMap::new();
        let mut count = 0;
        for entry in entries {
            if self.cancel.is_cancelled() {
                return Err("conflict");
            }
            let stamps = match &entry.stamps {
                Err(code) => {
                    record(status, &entry.label, 0, code);
                    continue;
                }
                Ok(stamps) => stamps.clone(),
            };
            if retry.is_none() && self.cache.get(&entry.name) == Some(&stamps) {
                next.insert(entry.name, stamps);
                continue;
            }
            let dir = grant.clone();
            let (entry, lines) = blocking(move || {
                let lines = dir.read(&entry);
                Ok((entry, lines))
            })
            .await?;
            let lines = match lines {
                Ok(lines) => lines,
                Err(code) => {
                    record(status, &entry.label, 0, code);
                    continue;
                }
            };
            if count + lines.len() > 1024 {
                // Keep this enumeration and its cursor across pages. Starting
                // over would starve later entries on a cold or manual rescan.
                tokio::task::yield_now().await;
                if self.cancel.is_cancelled() {
                    return Err("conflict");
                }
                let current = self.grant().await?;
                if current.target != grant.target || !current.same_mounts(&grant) {
                    return Err("identity");
                }
                count = 0;
            }
            count += lines.len();
            let failures = status.failed;
            let found = self
                .import(&grant, &entry, lines, status, retry.as_ref())
                .await?;
            if retry.is_some() && found {
                return Ok(());
            }
            if retry.is_none() && failures == status.failed {
                next.insert(entry.name, stamps);
            }
        }
        if retry.is_some() {
            return Err("incomplete");
        }
        self.cache = next;
        Ok(())
    }

    async fn import(
        &self,
        grant: &Grant,
        entry: &Entry,
        lines: Vec<DropLine>,
        status: &mut DropFolderStatus,
        retry: Option<&(String, String)>,
    ) -> Checked<bool> {
        let mut page = Vec::new();
        for line in lines {
            match line.item {
                Ok(item) if retry.is_some_and(|(key, _)| key != &item.key) => continue,
                Ok(item) if item.bt && !self.bt => {
                    record(status, &entry.label, line.line, "bt_disabled")
                }
                Ok(item) => {
                    page.push((line.line, item));
                    if page.len() == 32 || retry.is_some() {
                        self.submit(grant, entry, std::mem::take(&mut page), status, retry)
                            .await?;
                        if retry.is_some() {
                            return Ok(true);
                        }
                    }
                }
                Err(code) if retry.is_none() => record(status, &entry.label, line.line, code),
                Err(_) => continue,
            }
        }
        if !page.is_empty() {
            self.submit(grant, entry, page, status, None).await?;
        }
        Ok(false)
    }

    async fn submit(
        &self,
        grant: &Grant,
        entry: &Entry,
        page: Vec<(u32, DropItem)>,
        status: &mut DropFolderStatus,
        retry: Option<&(String, String)>,
    ) -> Checked<()> {
        if self.cancel.is_cancelled() {
            return Err("conflict");
        }
        let current = self.grant().await?;
        if current.target != grant.target || !current.same_mounts(grant) {
            return Err("identity");
        }
        let numbers: Vec<_> = page.iter().map(|(line, _)| *line).collect();
        let command = Command::Page {
            page: DropPage {
                label: entry.label.clone(),
                items: page,
            },
            directory: self.paths.output.to_str().ok_or("identity")?.into(),
            target: current.target,
            replacing: retry.map(|(_, task)| task.clone()),
            cancel: self.cancel.clone(),
        };
        let Reply::Codes(codes) = call(&self.actor, command).await? else {
            return Err("failed");
        };
        if codes.len() != numbers.len() {
            return Err("failed");
        }
        for (line, code) in numbers.into_iter().zip(codes) {
            record(status, &entry.label, line, code);
        }
        Ok(())
    }
}

fn finish_round(
    result: Checked<()>,
    watcher: &mut Option<RecommendedWatcher>,
    status: &mut DropFolderStatus,
) {
    status.scanning = false;
    if let Err(issue) = result {
        // Admission rechecks the directories on every page. At any boundary, the
        // snapshot owns live access errors; only the lost watch survives recovery.
        status.issue = match issue {
            "permission" | "identity" => {
                *watcher = None;
                "watch"
            }
            other => other,
        }
        .into();
    }
}

#[cfg(test)]
pub(super) async fn check_revoked_output(actor: DaemonActorHandle, paths: Arc<Paths>) {
    let grant = paths.inspect().unwrap();
    let mut status = DropFolderStatus::default();
    let mut runner = Runner {
        actor,
        paths: paths.clone(),
        identity: watch::channel(grant.identity.clone()).0,
        bt: false,
        cancel: CancellationToken::new(),
        wake: Arc::default(),
        send: watch::channel(status.clone()).0,
        cache: HashMap::new(),
    };
    let mut handle = Some(watcher(&paths, runner.wake.clone()).unwrap());
    let original = std::fs::metadata(&paths.output).unwrap().permissions();
    super::tests::mode(&paths.output, 0o555);
    let result = runner.scan(Arc::new(grant), &mut status, None).await;
    std::fs::set_permissions(&paths.output, original).unwrap();
    assert_eq!(result, Err("permission"));
    finish_round(result, &mut handle, &mut status);
    assert!(handle.is_none());
    assert_eq!(status.issue, "watch");
    assert_eq!(status.created, 0);
    assert!(paths.inspect().is_ok());
}

fn record(status: &mut DropFolderStatus, file: &str, line: u32, code: &str) {
    match code {
        "created" => status.created += 1,
        "duplicate" => status.duplicates += 1,
        "incomplete" => status.waiting += 1,
        _ => status.failed += 1,
    }
    if status.results.len() >= 50 {
        status.results.remove(0);
    }
    status.results.push(DropFolderResult {
        file: file.into(),
        line,
        code: code.into(),
    });
}
