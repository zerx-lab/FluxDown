//! Watch explicitly enabled roots only. Scheduled polling remains the recovery path.
use fluxdown_engine::db::Db;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(super) fn start(db: Db, cancel: CancellationToken) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel(32);
    tokio::spawn(async move {
        loop {
            let changed = db.subscription_changes();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let roots = match db.subscription_watch_roots().await {
                Ok(roots) => roots,
                Err(error) => {
                    tracing::warn!(%error,"folder watch unavailable; using scheduled refresh");
                    Vec::new()
                }
            };
            let sender = tx.clone();
            let _watcher = if roots.is_empty() {
                None
            } else {
                match tokio::task::spawn_blocking(move || watch(roots, sender)).await {
                    Ok(Ok(handle)) => Some(handle),
                    _ => {
                        tracing::warn!("folder watch failed; using scheduled refresh");
                        None
                    }
                }
            };
            tokio::select! {_ = cancel.cancelled()=>break, _=tx.closed()=>break, _=changed=>{}}
        }
    });
    rx
}
fn watch(
    roots: Vec<(String, String)>,
    tx: mpsc::Sender<String>,
) -> notify::Result<notify::RecommendedWatcher> {
    use notify::{
        EventKind, RecursiveMode, Watcher,
        event::{AccessKind, AccessMode},
    };
    let roots = std::sync::Arc::new(roots);
    let routes = roots.clone();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let paths = match &result {
            Ok(event) if event.need_rescan() => &[][..],
            Ok(event) => match event.kind {
                EventKind::Access(AccessKind::Close(AccessMode::Write)) => &event.paths,
                EventKind::Access(_) => return,
                _ => &event.paths,
            },
            Err(error) => {
                tracing::warn!(%error, "folder notification failed; refreshing");
                &[]
            }
        };
        for id in affected(&routes, paths) {
            if let Err(error) = tx.try_send(id.to_owned()) {
                tracing::debug!(%error,"folder refresh already queued or actor stopped")
            }
        }
    })?;
    let mut registered = std::collections::HashSet::new();
    for (_, path) in roots.iter() {
        if registered.insert(path)
            && let Err(error) =
                watcher.watch(std::path::Path::new(path), RecursiveMode::NonRecursive)
        {
            tracing::warn!(%error,"folder watch failed; using scheduled refresh");
        }
    }
    Ok(watcher)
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
}
