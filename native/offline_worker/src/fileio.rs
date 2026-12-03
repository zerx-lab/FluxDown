//! 本地文件读取：分片读取与前缀 sha256。

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const HASH_CHUNK: usize = 1024 * 1024;

fn join_error(error: tokio::task::JoinError) -> std::io::Error {
    std::io::Error::other(format!("blocking io task failed: {error}"))
}

/// 读取 `[start, start + len)`；文件不够长报 `UnexpectedEof`。
///
/// # Errors
/// 打开、定位或读取失败。
pub async fn read_range(path: PathBuf, start: u64, len: usize) -> std::io::Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::File::open(&path)?;
        file.seek(SeekFrom::Start(start))?;
        let mut buffer = vec![0u8; len];
        file.read_exact(&mut buffer)?;
        Ok(buffer)
    })
    .await
    .map_err(join_error)?
}

/// 文件前缀 sha256：只往前推进，已哈希的字节不会再读。
#[derive(Clone, Default)]
pub struct PrefixHasher {
    state: Sha256,
    hashed: u64,
}

impl PrefixHasher {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 已经并入哈希的字节数。
    #[must_use]
    pub fn hashed(&self) -> u64 {
        self.hashed
    }

    /// 把 `[hashed, upto)` 读进哈希。`upto <= hashed` 时什么都不做。
    ///
    /// # Errors
    /// 读取失败（此时哈希状态不变，可重试）。
    pub async fn advance(&mut self, path: &Path, upto: u64) -> std::io::Result<()> {
        if upto <= self.hashed {
            return Ok(());
        }
        let path = path.to_path_buf();
        let mut state = self.state.clone();
        let from = self.hashed;
        let advanced = tokio::task::spawn_blocking(move || -> std::io::Result<Sha256> {
            let mut file = std::fs::File::open(&path)?;
            file.seek(SeekFrom::Start(from))?;
            let mut remaining = upto - from;
            let mut buffer = vec![0u8; HASH_CHUNK];
            while remaining > 0 {
                let want = usize::try_from(remaining).map_or(HASH_CHUNK, |r| r.min(HASH_CHUNK));
                let slice = &mut buffer[..want];
                file.read_exact(slice)?;
                state.update(&*slice);
                remaining -= want as u64;
            }
            Ok(state)
        })
        .await
        .map_err(join_error)??;
        self.state = advanced;
        self.hashed = upto;
        Ok(())
    }

    /// 结束哈希，返回小写十六进制。
    #[must_use]
    pub fn finish_hex(self) -> String {
        hex::encode(self.state.finalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prefix_hash_matches_whole_file_hash_across_incremental_advances() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let mut hasher = PrefixHasher::new();
        hasher.advance(&path, 10).await.unwrap();
        hasher.advance(&path, 1_500_000).await.unwrap();
        hasher.advance(&path, 1_000).await.unwrap();
        hasher.advance(&path, 3_000_000).await.unwrap();
        assert_eq!(hasher.hashed(), 3_000_000);
        assert_eq!(hasher.finish_hex(), hex::encode(Sha256::digest(&data)));
    }

    #[tokio::test]
    async fn failed_advance_keeps_state_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short.bin");
        std::fs::write(&path, [1u8; 100]).unwrap();
        let mut hasher = PrefixHasher::new();
        assert!(hasher.advance(&path, 200).await.is_err());
        assert_eq!(hasher.hashed(), 0);
        hasher.advance(&path, 100).await.unwrap();
        assert_eq!(hasher.finish_hex(), hex::encode(Sha256::digest([1u8; 100])));
    }

    #[tokio::test]
    async fn read_range_returns_exact_slice_and_reports_short_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(read_range(path.clone(), 3, 4).await.unwrap(), b"3456");
        let error = read_range(path, 8, 5).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
