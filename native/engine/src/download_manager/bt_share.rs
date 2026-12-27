//! BEP 9 快照可用于分享磁力，但缺少 BEP 52 分片层时不能作为种子导出。

use super::{Db, SharedBtSession, is_magnet};
use crate::bt_downloader::rule_metadata::restore_magnet;
use crate::bt_downloader::{self, TorrentSource};
use crate::bt_local_seed::{LocalSeedError, TorrentShare, torrent_share};
use crate::bt_types::BtHandle;
use crate::bt_verify::matching_layer_update;
use crate::logger::log_info;
use std::sync::Arc;

pub(super) async fn prepare(
    db: Db,
    task_id: String,
    include_torrent: bool,
    extras: Vec<String>,
    session: Option<Arc<SharedBtSession>>,
    data_dir: String,
) -> Result<(TorrentShare, Option<Vec<u8>>), LocalSeedError> {
    let db_error = |error: crate::error::DbError| LocalSeedError::Operation(format!("{error:#}"));
    let task = db
        .load_task_by_id(&task_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| LocalSeedError::InvalidArgument("task not found".to_owned()))?;
    let stored = db
        .load_torrent_file_bytes(&task_id)
        .await
        .map_err(db_error)?
        .filter(|bytes| !bytes.is_empty());
    let url = task.url;
    let handle = match session {
        Some(session) if include_torrent && stored.is_some() && is_magnet(&url) => {
            session.cached_handle(&task_id).await
        }
        _ => None,
    };
    tokio::task::spawn_blocking(move || {
        if let Some(bytes) = stored {
            let mut share = torrent_share(&bytes, &extras)?;
            if is_magnet(&url) {
                crate::bt_downloader::rule_metadata::append_magnet_web_seeds(
                    &mut share.magnet,
                    &url,
                );
            }
            let torrent = if !include_torrent {
                None
            } else if share.info_hash_v2.is_empty() {
                Some(bytes)
            } else {
                Some(export_torrent_bytes(
                    &task_id, &url, bytes, handle, &data_dir,
                )?)
            };
            return Ok((share, torrent));
        }
        if !is_magnet(&url) {
            return Err(LocalSeedError::InvalidArgument(
                "not a BitTorrent task".to_owned(),
            ));
        }
        let info_hash = TorrentSource::Magnet(url.clone())
            .info_hash_hex()
            .ok_or_else(|| LocalSeedError::InvalidArgument("invalid magnet link".to_owned()))?;
        let info_hash_v2 = librqbit::Magnet::parse(&bt_downloader::normalize_magnet(&url))
            .ok()
            .and_then(|magnet| magnet.as_id32())
            .map(|hash| hash.as_string())
            .unwrap_or_default();
        let name = bt_downloader::magnet_display_name(&url).unwrap_or_default();
        let magnet = bt_downloader::magnet_with_trackers(&url, &extras);
        Ok((
            TorrentShare {
                info_hash,
                info_hash_v2,
                name,
                magnet,
            },
            None,
        ))
    })
    .await
    .map_err(|error| LocalSeedError::Operation(format!("torrent share worker: {error}")))?
}

fn export_torrent_bytes(
    task_id: &str,
    url: &str,
    stored: Vec<u8>,
    handle: Option<BtHandle>,
    data_dir: &str,
) -> Result<Vec<u8>, LocalSeedError> {
    let snapshot = librqbit::torrent_from_bytes(&stored)
        .map_err(|error| LocalSeedError::Operation(format!("invalid torrent: {error}")))?;
    if snapshot
        .validate_with_known_piece_layers()
        .map_err(|error| LocalSeedError::Operation(format!("invalid torrent: {error}")))?
        .has_all_piece_layers()
    {
        return Ok(stored);
    }
    let missing =
        || LocalSeedError::Operation("cannot export torrent: missing v2 piece layers".to_owned());
    if !is_magnet(url) {
        return Err(missing());
    }
    // 会话缓存可能带有临时追加的 tracker；只借用已校验的层，出口仍取自原磁力。
    if let Some(handle) = handle {
        match handle.with_metadata(|meta| meta.torrent_bytes.clone()) {
            Ok(bytes) if matching_layer_update(&snapshot, &bytes, |_| false) => {
                return restore_magnet(&bytes, url).map_err(LocalSeedError::Operation);
            }
            Ok(_) => {}
            Err(error) => log_info!(
                "[BT] torrent export {}: live metadata unavailable: {:#}",
                task_id,
                error
            ),
        }
    }
    let path = crate::bt_partfile::persistence_dir(data_dir)
        .join(format!("{}.torrent", snapshot.info_hash.as_string()));
    let cached = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
        Err(error) => {
            return Err(LocalSeedError::Operation(format!(
                "cannot read cached torrent: {error}"
            )));
        }
    };
    if !matching_layer_update(&snapshot, &cached, |_| false) {
        return Err(missing());
    }
    restore_magnet(&cached, url).map_err(LocalSeedError::Operation)
}
