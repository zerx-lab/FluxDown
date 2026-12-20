//! BEP 9 快照可用于分享磁力，但缺少 BEP 52 分片层时不能作为种子导出。

use super::{DownloadManager, is_magnet};
use crate::bt_local_seed::LocalSeedError;
use crate::bt_rule_metadata::restore_magnet;
use crate::bt_verify::matching_layer_update;
use crate::logger::log_info;

impl DownloadManager {
    pub(super) async fn export_torrent_bytes(
        &self,
        task_id: &str,
        url: &str,
        stored: Vec<u8>,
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
        let missing = || {
            LocalSeedError::Operation("cannot export torrent: missing v2 piece layers".to_owned())
        };
        if !is_magnet(url) {
            return Err(missing());
        }
        // 会话缓存可能带有临时追加的 tracker；只借用已校验的层，出口仍取自原磁力。
        if let Some(session) = &self.bt_session
            && let Some(handle) = session.cached_handle(task_id).await
        {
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
        let path = crate::bt_partfile::persistence_dir(&self.app_data_dir)
            .join(format!("{}.torrent", snapshot.info_hash.as_string()));
        let cached = match tokio::fs::read(path).await {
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
}
