//! 与源站矛盾的文件记录，不再使用。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use fluxlink_proto::ticket::ContentBinding;

use crate::private;

const FILE: &str = "rejected.json";
/// 超出时丢掉最旧的。
const MOST: usize = 256;

type Pair = ([u8; 16], [u8; 32]);

/// 与源站矛盾的查询结果。存盘后不再使用，重启也不会重新接受已经丢弃的数据。
pub(crate) struct Rejected {
    path: PathBuf,
    known: Mutex<Vec<Pair>>,
}

fn pair(binding: &ContentBinding) -> Pair {
    (binding.mapping_id, binding.content_id.blake3_root_hash)
}

impl Rejected {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(FILE);
        let known = match std::fs::read(&path) {
            // 读不懂时从空的开始：再次用到其中的文件时会重新核对。
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, "the rejected files were not read");
                Vec::new()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            known: Mutex::new(known),
        })
    }

    pub(crate) fn contains(&self, binding: &ContentBinding) -> bool {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.contains(&pair(binding))
    }

    /// 会写磁盘。写入失败时本次运行内仍然有效。
    pub(crate) fn add(&self, binding: &ContentBinding) -> io::Result<()> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.contains(&pair(binding)) {
            return Ok(());
        }
        known.push(pair(binding));
        let extra = known.len().saturating_sub(MOST);
        known.drain(..extra);
        private::store(&self.path, &serde_json::to_vec(&*known)?)
    }
}
