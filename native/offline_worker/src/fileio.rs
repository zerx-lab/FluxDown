//! 暂存文件：HTTP 中转分片的落盘写入（边写边算接收哈希）与清理。
//!
//! [`Slot`] 把一个暂存文件和它占用的账本预留绑在一起：不管分片传完、出错还是任务被中止，都是先删文件、
//! 再归还预留，账本上的空间不会在文件还在盘上时就被别人拿走。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use crate::ledger::Reservation;

/// 合并小块再落盘：来源每次给 16–64 KiB，攒到 1 MiB 才发起一次写。
const WRITE_BUFFER: usize = 1024 * 1024;

/// 一个暂存文件的写入器。
pub struct StagedWriter {
    writer: BufWriter<File>,
    hasher: Option<Sha256>,
    written: u64,
}

impl StagedWriter {
    /// 创建（或截断）暂存文件，缺失的父目录一并创建。`hashing` 为真时边写边算 sha256（接收哈希）。
    ///
    /// # Errors
    /// 建目录或建文件失败。
    pub async fn create(path: &Path, hashing: bool) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = File::create(path).await?;
        Ok(Self {
            writer: BufWriter::with_capacity(WRITE_BUFFER, file),
            hasher: hashing.then(Sha256::new),
            written: 0,
        })
    }

    /// 追加一块数据。
    ///
    /// # Errors
    /// 写入失败（磁盘满等）。失败后写入器不可再用。
    pub async fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.writer.write_all(data).await?;
        if let Some(hasher) = &mut self.hasher {
            hasher.update(data);
        }
        self.written = self.written.saturating_add(data.len() as u64);
        Ok(())
    }

    /// 已经写入（含缓冲中）的字节数。
    #[must_use]
    pub fn written(&self) -> u64 {
        self.written
    }

    /// 刷出缓冲并关闭，返回总字节数与接收哈希（未开启哈希时为 `None`）。
    ///
    /// # Errors
    /// 刷盘失败。
    pub async fn finish(mut self) -> std::io::Result<(u64, Option<[u8; 32]>)> {
        self.writer.flush().await?;
        Ok((
            self.written,
            self.hasher.map(|hasher| hasher.finalize().into()),
        ))
    }
}

/// 删除暂存文件。文件本来就不在不算错；其它失败只记日志（磁盘占用由任务目录的整体清理兜底）。
pub async fn remove_staged(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(file = %path.display(), %error, "remove staged file failed");
        }
    }
}

/// 一个暂存文件连同它占用的账本预留。
///
/// 正常收尾用 [`Slot::discard`]（异步删除）；出错或任务被中止时 future 被丢弃，[`Drop`] 会同步删掉文件。
/// 两条路径都是「先删文件、后还预留」：`Drop::drop` 先于字段析构执行，`reservation` 字段随后才被丢弃。
pub struct Slot {
    path: PathBuf,
    removed: bool,
    reservation: Reservation,
}

impl Slot {
    #[must_use]
    pub fn new(path: PathBuf, reservation: Reservation) -> Self {
        Self {
            path,
            removed: false,
            reservation,
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 预留的字节数。
    #[must_use]
    pub fn reserved(&self) -> u64 {
        self.reservation.bytes()
    }

    /// 在已有预留上追加（长度未知的来源边收边涨）。
    ///
    /// # Errors
    /// 账本放不下。
    pub fn grow(&mut self, extra: u64) -> Result<(), crate::ledger::ReserveError> {
        self.reservation.try_grow(extra)
    }

    /// 同 [`Self::grow`]，但放不下就排队等（先来先服务），`cancel` 触发时放弃；已有的预留不变。
    ///
    /// # Errors
    /// 追加后总量超过账本容量 / 等待期间被取消。
    pub async fn grow_wait(
        &mut self,
        extra: u64,
        cancel: &CancellationToken,
    ) -> Result<(), crate::ledger::ReserveError> {
        self.reservation.grow(extra, cancel).await
    }

    /// 把预留缩到 `bytes`（文件实际大小已知、不会再涨）。
    pub fn shrink_to(&mut self, bytes: u64) {
        self.reservation.shrink_to(bytes);
    }

    /// 删除文件并归还预留。
    pub async fn discard(mut self) {
        remove_staged(&self.path).await;
        self.removed = true;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(file = %self.path.display(), %error, "remove staged file failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn receive_hash_covers_every_write_and_matches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("1");
        let data: Vec<u8> = (0..2_500_000u32).map(|i| (i % 251) as u8).collect();

        let mut writer = StagedWriter::create(&path, true).await.unwrap();
        for chunk in data.chunks(65_536) {
            writer.write(chunk).await.unwrap();
        }
        assert_eq!(writer.written(), data.len() as u64);
        let (written, digest) = writer.finish().await.unwrap();
        assert_eq!(written, data.len() as u64);
        assert_eq!(digest, Some(Sha256::digest(&data).into()));
        assert_eq!(std::fs::read(&path).unwrap(), data);
    }

    #[tokio::test]
    async fn create_truncates_and_hashing_can_be_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("buf");
        std::fs::write(&path, b"stale content that is long").unwrap();
        let mut writer = StagedWriter::create(&path, false).await.unwrap();
        writer.write(b"new").await.unwrap();
        let (written, digest) = writer.finish().await.unwrap();
        assert_eq!((written, digest), (3, None));
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[tokio::test]
    async fn removing_a_missing_file_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone");
        std::fs::write(&path, b"x").unwrap();
        remove_staged(&path).await;
        assert!(!path.exists());
        remove_staged(&path).await;
    }

    #[tokio::test]
    async fn slot_removes_its_file_and_returns_the_reservation_on_every_path() {
        let ledger = crate::ledger::DiskLedger::new(100);
        let dir = tempfile::tempdir().unwrap();

        // 正常收尾。
        let path = dir.path().join("a");
        std::fs::write(&path, b"data").unwrap();
        let slot = Slot::new(path.clone(), ledger.try_reserve(60).unwrap());
        assert_eq!((slot.reserved(), ledger.available()), (60, 40));
        slot.discard().await;
        assert!(!path.exists());
        assert_eq!(ledger.reserved(), 0);

        // 被中止 / 出错：future 丢弃时同步删除。
        let path = dir.path().join("b");
        std::fs::write(&path, b"data").unwrap();
        let slot = Slot::new(path.clone(), ledger.try_reserve(70).unwrap());
        drop(slot);
        assert!(!path.exists());
        assert_eq!(ledger.reserved(), 0);

        // 文件还没建出来就被丢弃：不报错，预留照样归还。
        let slot = Slot::new(dir.path().join("never"), ledger.try_reserve(10).unwrap());
        drop(slot);
        assert_eq!(ledger.reserved(), 0);
    }

    #[test]
    fn slot_growth_and_shrink_follow_the_ledger() {
        let ledger = crate::ledger::DiskLedger::new(100);
        let dir = tempfile::tempdir().unwrap();
        let mut slot = Slot::new(dir.path().join("buf"), ledger.try_reserve(10).unwrap());
        slot.grow(50).unwrap();
        assert_eq!(ledger.reserved(), 60);
        assert!(slot.grow(50).is_err());
        slot.shrink_to(20);
        assert_eq!(ledger.reserved(), 20);
    }
}
