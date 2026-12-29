//! 取自社区的文件的两份记录：与源站矛盾的不再使用；用过的都留给用户举报。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use fluxlink_proto::ticket::ContentBinding;
use serde::{Deserialize, Serialize};

use crate::{private, unix_now};

const FILE: &str = "rejected.json";
const RECEIVED: &str = "received.json";
/// 举报入口只列最近的这些。
const MOST_RECEIVED: usize = 50;
const RECEIVED_SECS: i64 = 30 * 24 * 3600;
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

/// 一个用过社区数据的下载；与源站不一致的也在内。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Received {
    /// 控制面的来源映射编号，十六进制。
    pub mapping_id: String,
    /// 源站给出的文件名。
    pub file_name: String,
    /// Unix 秒。
    pub at: i64,
}

/// 账号目录里最近 30 天的记录，新的在前。节点是否打开都可以调用。
pub fn received(dir: &Path) -> io::Result<Vec<Received>> {
    let mut list: Vec<Received> = match std::fs::read(dir.join(RECEIVED)) {
        // 读不懂时从空的开始，之后的下载才能继续记录。
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(%error, "the files from the community were not read");
            Vec::new()
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let oldest = unix_now().saturating_sub(RECEIVED_SECS);
    list.retain(|file| file.at >= oldest);
    Ok(list)
}

/// 一个账号的两份记录。
pub(crate) struct Records {
    dir: PathBuf,
    pub(crate) rejected: Rejected,
    /// 改写 `received.json` 时持有。
    writing: Mutex<()>,
}

impl Records {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            dir: dir.to_owned(),
            rejected: Rejected::open(dir)?,
            writing: Mutex::default(),
        })
    }

    /// 会读写磁盘。
    pub(crate) fn receive(&self, binding: &ContentBinding, file_name: &str) -> io::Result<()> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mapping_id = crate::cloud::hex(&binding.mapping_id);
        let mut list = received(&self.dir)?;
        list.retain(|file| file.mapping_id != mapping_id);
        list.insert(
            0,
            Received {
                mapping_id,
                file_name: file_name.to_owned(),
                at: unix_now(),
            },
        );
        list.truncate(MOST_RECEIVED);
        private::store(&self.dir.join(RECEIVED), &serde_json::to_vec(&list)?)
    }
}
