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
            } else if share.info_hash_v2.is_empty() || !is_magnet(&url) {
                // 用户提供的种子原样导出：缺分片层也是它本来的样子，下载时再向对端补齐。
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

/// 磁力任务的快照：补齐分片层后导出，补不齐则拒绝。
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// 两个分片的纯 v2 种子，没有根级 `piece layers`。
    fn torrent_without_layers() -> (Vec<u8>, String) {
        let root = Sha256::digest([0xff_u8; 64]);
        let info = [
            b"d9:file treed1:ad0:d6:lengthi32768e11:pieces root32:".as_slice(),
            &root,
            b"eee12:meta versioni2e4:name1:a12:piece lengthi16384ee",
        ]
        .concat();
        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}",
            hex::encode(Sha256::digest(&info))
        );
        ([b"d4:info".as_slice(), &info, b"e"].concat(), magnet)
    }

    #[tokio::test]
    async fn missing_layers_only_block_exporting_a_magnet_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_string_lossy().into_owned();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let (bytes, magnet) = torrent_without_layers();
        for (id, url) in [
            ("file", "torrent-file://local"),
            ("magnet", magnet.as_str()),
        ] {
            db.insert_task(id, url, "a", &data_dir, 1, 32768, "", "", "", 0)
                .await
                .unwrap();
            db.save_torrent_file_bytes(id, &bytes).await.unwrap();
        }
        let export = |id: &str| {
            prepare(
                db.clone(),
                id.to_owned(),
                true,
                Vec::new(),
                None,
                data_dir.clone(),
            )
        };

        let (share, torrent) = export("file").await.unwrap();
        assert!(!share.info_hash_v2.is_empty());
        assert_eq!(torrent.as_deref(), Some(bytes.as_slice()));

        let error = export("magnet").await.unwrap_err();
        assert!(
            matches!(&error, LocalSeedError::Operation(message) if message.contains("missing v2 piece layers")),
            "{error:?}"
        );
    }
}
