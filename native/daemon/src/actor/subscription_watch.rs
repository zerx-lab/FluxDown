//! Watch explicitly enabled roots only; retry unavailable watches ever less often.
//! No periodic work while healthy (or when no watch was requested).
use crate::watch_backoff::WatchBackoff;
use fluxdown_engine::db::Db;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

pub(super) fn start(db: Db, cancel: CancellationToken) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel(32);
    tokio::spawn(async move {
        let broken = Arc::new(Notify::new());
        let mut previous_unavailable = HashSet::new();
        let mut backoff = WatchBackoff::default();
        loop {
            let changed = db.subscription_changes();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let (roots, mut unavailable, lookup_failed) = match db.subscription_watch_roots().await
            {
                Ok((roots, unavailable)) => (roots, unavailable, false),
                Err(error) => {
                    tracing::warn!(%error,"folder watch unavailable; using scheduled refresh");
                    (Vec::new(), previous_unavailable.clone(), true)
                }
            };
            let all: HashSet<_> = roots.iter().map(|(id, _)| id.clone()).collect();
            let sender = tx.clone();
            let _watcher = if roots.is_empty() {
                None
            } else {
                let broken = broken.clone();
                match tokio::task::spawn_blocking(move || watch(roots, sender, broken)).await {
                    Ok(Ok((handle, failed))) => {
                        unavailable.extend(failed);
                        Some(handle)
                    }
                    _ => {
                        tracing::warn!("folder watch failed; using scheduled refresh");
                        unavailable.extend(all.iter().cloned());
                        None
                    }
                }
            };
            // A recovered root may already contain new files and will not
            // necessarily emit a notification when the watch is installed.
            for id in previous_unavailable.difference(&unavailable) {
                if all.contains(id) {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        result = tx.send(id.clone()) => {
                            if result.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            let retry = lookup_failed || !unavailable.is_empty();
            // Everything recovered, or another root was just lost.
            if !retry || !unavailable.is_subset(&previous_unavailable) {
                backoff.reset();
            }
            previous_unavailable = unavailable;
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tx.closed() => break,
                _ = changed => backoff.reset(),
                _ = broken.notified() => {},
                _ = tokio::time::sleep(backoff.delay()), if retry => backoff.lengthen(),
            }
        }
    });
    rx
}

fn watch(
    roots: Vec<(String, String)>,
    tx: mpsc::Sender<String>,
    broken: Arc<Notify>,
) -> notify::Result<(notify::RecommendedWatcher, HashSet<String>)> {
    use notify::{
        EventKind, RecursiveMode, Watcher,
        event::{AccessKind, AccessMode, ModifyKind},
    };
    let roots = Arc::new(roots);
    let routes = roots.clone();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let paths = match &result {
            Ok(event) if event.need_rescan() => {
                broken.notify_one();
                &[][..]
            }
            Ok(event) => match event.kind {
                EventKind::Access(AccessKind::Close(AccessMode::Write)) => &event.paths,
                EventKind::Access(_) => return,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) => {
                    if routes.iter().any(|(_, root)| {
                        event
                            .paths
                            .iter()
                            .any(|path| path == std::path::Path::new(root))
                    }) {
                        broken.notify_one();
                    }
                    &event.paths
                }
                _ => &event.paths,
            },
            Err(error) => {
                tracing::warn!(%error, "folder notification failed; refreshing");
                broken.notify_one();
                &[]
            }
        };
        for id in affected(&routes, paths) {
            if let Err(error) = tx.try_send(id.to_owned()) {
                tracing::debug!(%error,"folder refresh already queued or actor stopped");
            }
        }
    })?;
    let mut registered = HashSet::new();
    let mut failed = HashSet::new();
    for (_, path) in roots.iter() {
        if registered.insert(path)
            && let Err(error) =
                watcher.watch(std::path::Path::new(path), RecursiveMode::NonRecursive)
        {
            tracing::warn!(%error,"folder watch failed; using scheduled refresh");
            failed.insert(path);
        }
    }
    let unavailable = roots
        .iter()
        .filter_map(|(id, path)| failed.contains(path).then_some(id.clone()))
        .collect();
    Ok((watcher, unavailable))
}

fn affected<'a>(
    roots: &'a [(String, String)],
    paths: &[std::path::PathBuf],
) -> std::collections::HashSet<&'a str> {
    roots
        .iter()
        .filter_map(|(id, root)| {
            let root = std::path::Path::new(root);
            (paths.is_empty()
                || paths
                    .iter()
                    .any(|path| path == root || path.parent() == Some(root)))
            .then_some(id.as_str())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::affected;
    #[test]
    fn recursive_events_route_once_to_each_owner() {
        let roots = [
            ("a".into(), "/in".into()),
            ("a".into(), "/in/sub".into()),
            ("b".into(), "/in/sub".into()),
            ("c".into(), "/other".into()),
        ];
        assert_eq!(
            affected(&roots, &["/in/sub".into(), "/in/sub/file".into()]),
            ["a", "b"].into()
        );
        assert_eq!(affected(&roots, &[]), ["a", "b", "c"].into());
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn unavailable_root_recovers_automatically_and_replacement_is_denied()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::watch_backoff::FIRST as RECOVERY_DELAY;
        use fluxdown_engine::{db::Db, model::RssSourceInfo, subscription_local::FOLDER};
        use std::{fs, path::PathBuf, time::Duration};
        use tokio::time::{sleep, timeout};
        use tokio_util::sync::CancellationToken;

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                if let Err(error) = fs::remove_dir_all(&self.0) {
                    tracing::warn!(%error, "subscription watch fixture cleanup failed");
                }
            }
        }

        let temp = std::env::temp_dir()
            .canonicalize()?
            .join(format!("subscription-watch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&temp)?;
        let fixture = Fixture(temp);
        let data = fixture.0.join("data");
        let input = fixture.0.join("input");
        let output = fixture.0.join("output");
        let hidden = fixture.0.join("unmounted");
        for path in [&data, &input, &output] {
            fs::create_dir(path)?;
        }
        let db = Db::open(&data).await?;
        let id = db
            .administer_subscription_folders(
                &data,
                &[
                    "authorize".into(),
                    input.display().to_string(),
                    output.display().to_string(),
                ],
            )
            .await?;
        db.insert_rss_source(&RssSourceInfo {
            source_id: "folder".into(),
            provider_id: FOLDER.into(),
            provider_config: r#"{"watch":true}"#.into(),
            url: format!("folder://{id}"),
            save_dir: output.display().to_string(),
            enabled: true,
            ..Default::default()
        })
        .await?;

        fs::rename(&input, &hidden)?;
        let (roots, unavailable) = db.subscription_watch_roots().await?;
        assert!(roots.is_empty() && unavailable.contains("folder"));
        let cancel = CancellationToken::new();
        let mut events = super::start(db.clone(), cancel.clone());
        assert!(timeout(RECOVERY_DELAY * 3, events.recv()).await.is_err());

        // A different directory at the approved path is neither watched nor imported.
        fs::create_dir(&input)?;
        fs::write(input.join("replacement.txt"), "https://example.org/other")?;
        assert!(timeout(RECOVERY_DELAY * 3, events.recv()).await.is_err());
        let (roots, unavailable) = db.subscription_watch_roots().await?;
        assert!(roots.is_empty() && unavailable.contains("folder"));
        fs::remove_dir_all(&input)?;
        fs::rename(&hidden, &input)?;
        assert_eq!(
            timeout(Duration::from_secs(5), events.recv()).await?,
            Some("folder".into())
        );
        assert!(timeout(RECOVERY_DELAY * 3, events.recv()).await.is_err());
        fs::write(input.join("new.txt"), "https://example.org/file")?;
        assert_eq!(
            timeout(Duration::from_secs(5), events.recv()).await?,
            Some("folder".into())
        );

        // Lose an active watch and restore the same directory. Discard native
        // rename events while absent; the recovered watch sends a refresh.
        fs::rename(&input, &hidden)?;
        sleep(RECOVERY_DELAY * 3).await;
        while events.try_recv().is_ok() {}
        fs::rename(&hidden, &input)?;
        assert_eq!(
            timeout(Duration::from_secs(5), events.recv()).await?,
            Some("folder".into())
        );
        cancel.cancel();
        db.close().await;
        Ok(())
    }
}
