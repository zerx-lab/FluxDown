//! Resolve a magnet without allocating live torrent storage or requesting pieces.
use super::{
    BtDownloadParams, DownloadError, STATUS_PREPARING, TorrentSource, mark_duplicate_torrent,
    normalize_magnet,
};
use crate::bt_rule_metadata::{Metadata, inspect, restore_magnet};
use crate::downloader::ProgressUpdate;
use librqbit::{AddTorrentOptions, AddTorrentResponse, Magnet, api::TorrentIdOrHash};
use std::{net::SocketAddr, time::Duration};

#[derive(Default)]
pub(crate) struct Discovery {
    peers: Vec<SocketAddr>,
}

impl Discovery {
    pub(super) fn apply(self, options: &mut AddTorrentOptions) {
        if !self.peers.is_empty() {
            options.initial_peers = Some(self.peers);
        }
    }
}

pub(crate) struct Resolved {
    pub(crate) metadata: Metadata,
    pub(crate) discovery: Discovery,
}

async fn reject_duplicate(p: &BtDownloadParams, hash: &str) -> Result<(), DownloadError> {
    let short = hash
        .get(..40)
        .ok_or_else(|| DownloadError::Other("invalid BT identity".into()))?;
    let id = short
        .parse()
        .map_err(|_| DownloadError::Other("invalid BT hash".into()))?;
    if let Some(handle) = p.session.get(TorrentIdOrHash::Hash(id)) {
        let owner = p.shared_bt.task_for_torrent(handle.id()).await;
        if owner.as_deref() != Some(&p.task_id) {
            return Err(mark_duplicate_torrent(
                &p.db,
                &p.task_id,
                owner.as_deref().unwrap_or("unknown"),
            )
            .await);
        }
        return Err(DownloadError::Other(
            "unexpected live torrent before rule selection".into(),
        ));
    }
    Ok(())
}

async fn discover(p: &BtDownloadParams) -> Result<(Vec<u8>, Discovery), DownloadError> {
    let TorrentSource::Magnet(url) = &p.torrent_source else {
        return Err(DownloadError::Other("expected magnet".into()));
    };
    // A rule, not a magnet's `so` range, makes the file decision. Don't expand
    // arbitrary ranges or pass web seeds into the metadata-only request.
    let original = url::Url::parse(&normalize_magnet(url))
        .map_err(|_| DownloadError::Other("invalid magnet".into()))?;
    let probe = {
        let prefix = "magnet:?";
        let mut probe =
            url::form_urlencoded::Serializer::for_suffix(prefix.to_owned(), prefix.len());
        probe.extend_pairs(
            original
                .query_pairs()
                .filter(|(key, _)| matches!(key.as_ref(), "xt" | "tr")),
        );
        probe.finish()
    };
    let magnet =
        Magnet::parse(&probe).map_err(|_| DownloadError::Other("invalid magnet".into()))?;
    if let Some(v1) = magnet.as_id20() {
        reject_duplicate(p, &v1.as_string()).await?;
    }
    if let Some(v2) = magnet.as_id32() {
        reject_duplicate(p, &v2.truncate_for_dht().as_string()).await?;
    }
    let mut options = AddTorrentOptions {
        list_only: true,
        disable_web_seeds: true,
        ..Default::default()
    };
    let input = p
        .shared_bt
        .add_input(&TorrentSource::Magnet(probe), &mut options);
    let session = p.session.clone();
    let cancel = p.cancel_token.clone();
    let task_id = p.task_id.clone();
    let progress = p.progress_tx.clone();
    let closing = p.shared_bt.closing_token();
    let guard = p.shared_bt.inflight_guard();
    let listed = p.bt_runtime.spawn(async move {
        let _guard = guard;
        let listing = session.add_torrent(input,Some(options));
        tokio::pin!(listing);
        let deadline = tokio::time::sleep(Duration::from_secs(120));
        tokio::pin!(deadline);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(DownloadError::Cancelled),
                () = closing.cancelled() => return Err(DownloadError::Cancelled),
                () = &mut deadline => return Err(DownloadError::Other("BT metadata timeout".into())),
                result = &mut listing => return match result {
                    Ok(AddTorrentResponse::ListOnly(listed)) => Ok(listed),
                    Ok(_) => Err(DownloadError::Other("unexpected live BT response to metadata request".into())),
                    Err(e) => Err(DownloadError::Other(format!("BT metadata: {e:#}"))),
                },
                _ = heartbeat.tick() => {
                    if let Err(error) = progress.try_send(ProgressUpdate {task_id:task_id.clone(),status:STATUS_PREPARING,..Default::default()}) {
                        tracing::debug!("BT metadata heartbeat not delivered: {error}");
                    }
                }
            }
        }
    }).await.map_err(|e| DownloadError::Other(format!("BT metadata worker: {e:#}")))??;
    let bytes = restore_magnet(&listed.torrent_bytes, url).map_err(DownloadError::Other)?;
    Ok((
        bytes,
        Discovery {
            peers: listed.seen_peers,
        },
    ))
}

pub(crate) async fn resolve_rule_metadata(
    p: &mut BtDownloadParams,
    cached_metadata: Option<Metadata>,
) -> Result<Resolved, DownloadError> {
    p.db.update_task_status(&p.task_id, STATUS_PREPARING, "")
        .await?;
    let (metadata, mut discovery) = match &p.torrent_source {
        TorrentSource::TorrentFileBytes(bytes) => (
            // BEP 9 can supply only info; admission already checked cached bytes
            // against the original magnet, not as a complete uploaded .torrent.
            match cached_metadata {
                Some(metadata) => metadata,
                None => inspect(bytes, None).map_err(DownloadError::Other)?,
            },
            Discovery::default(),
        ),
        TorrentSource::Magnet(url) => {
            let (bytes, discovery) = discover(p).await?;
            let metadata = inspect(&bytes, Some(url)).map_err(DownloadError::Other)?;
            // Once private status is known, never rediscover via public trackers,
            // including after cancellation, rejection, or a cold restart.
            if p.cancel_token.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            p.db.save_torrent_file_bytes(&p.task_id, &bytes).await?;
            p.torrent_source = TorrentSource::TorrentFileBytes(bytes);
            (metadata, discovery)
        }
    };
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    for hash in metadata.v1.iter().chain(metadata.v2.iter()) {
        reject_duplicate(p, hash).await?;
    }
    if metadata.private {
        discovery.peers.clear();
    }
    Ok(Resolved {
        metadata,
        discovery,
    })
}
