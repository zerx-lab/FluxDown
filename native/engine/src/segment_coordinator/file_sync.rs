//! 落盘闸门、预分配与可持久化进度。

use super::GateState;
use super::MIN_SYNC_GAP;
use super::SegState;
use super::split::LiveSegment;
use crate::error::DownloadError;
#[cfg(any(windows, target_os = "linux"))]
use crate::logger::log_info;
use crate::temp_file_guard::TempFileGuard;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::time::Instant;
use tokio::fs::OpenOptions;
use tokio::sync::Notify;

/// 默认 BufWriter 容量（低速/小段场景）。
pub(super) const BUF_WRITER_CAPACITY_SMALL: usize = 256 * 1024; // 256 KB

/// 中等段（4-32 MB）使用 512 KB 缓冲区，减少系统调用频率。
pub(super) const BUF_WRITER_CAPACITY_MEDIUM: usize = 512 * 1024; // 512 KB

/// 大段（>32 MB）使用 1 MB 缓冲区，充分利用高速连接。
pub(super) const BUF_WRITER_CAPACITY_LARGE: usize = 1024 * 1024; // 1 MB

/// 根据段剩余字节数动态选择 BufWriter 容量。
/// 大段使用更大的缓冲区以减少 write 系统调用频率；
/// 小段使用较小缓冲区避免内存浪费。
pub(super) fn buf_writer_capacity_for_segment(remaining_bytes: i64) -> usize {
    const THRESHOLD_LARGE: i64 = 32 * 1024 * 1024; // 32 MB
    const THRESHOLD_MEDIUM: i64 = 4 * 1024 * 1024; //  4 MB
    if remaining_bytes >= THRESHOLD_LARGE {
        BUF_WRITER_CAPACITY_LARGE
    } else if remaining_bytes >= THRESHOLD_MEDIUM {
        BUF_WRITER_CAPACITY_MEDIUM
    } else {
        BUF_WRITER_CAPACITY_SMALL
    }
}

/// 全局（单文件级）fdatasync 合并闸。
///
/// `fdatasync(fd)` 刷的是【整个文件 inode】的脏页，与调用它的具体 fd 无关。多段
/// 下载中每个 worker 各持一个指向同一文件的 fd，若各自周期性 fsync，则文件会被
/// 重复整盘刷写（N 段 → 每周期 N 次）。本闸把并发的 fsync 请求合并为全局每
/// [`MIN_SYNC_GAP`] 至多一次。
///
/// # 正确性契约
///
/// 闸记录最近一次【已完成】fdatasync 的**起始时刻** `S`。fdatasync 保证刷入所有
/// 在其【起始】前发起的写入，故凡在 `S` 之前完成的写入（其字节此刻已在 OS 页
/// 缓存）此刻均已持久化到磁盘。调用方须先 `file.flush()` 把自己的 BufWriter 落入
/// 页缓存、记下快照时刻 `snap_t`，**仅当** `S >= snap_t` 时才把该快照偏移写入
/// DB，从而维持 "DB 偏移 <= 已持久化字节" 不变式（BUG-COORD-FSYNC）。因判据用
/// fsync 的【起始】而非完成时刻，即便复用他段触发的 fsync，也绝不会信任一次早于
/// 自身 flush 的 fsync（Windows 共享文件缓存同理）。
///
/// 周期落库走 [`FileSyncGate::kick_background`]：fdatasync 在阻塞线程池里跑，
/// worker 不等它、继续读 socket，下个落库周期再按 `S` 提交已被覆盖的快照。
/// macOS 上 `sync_data` 是 `F_FULLFSYNC`（实测 256MB 脏页 242ms），旧做法在读
/// 循环里同步等待，每 3s 让所有连接停读一次。段完成用 [`FileSyncGate::sync_covering`]
/// 同步等待覆盖，二者共享同一份状态与合并判据。
#[derive(Clone)]
pub(super) struct FileSyncGate {
    inner: Arc<StdMutex<GateState>>,
    notify: Arc<Notify>,
    stats: Arc<DiskStats>,
}

/// 一次协调器运行的落盘耗时。慢存储（SD 卡、U 盘）上速度起伏时，据此区分是写卡慢，
/// 还是网络或反复重建请求造成的。
#[derive(Default)]
pub(super) struct DiskStats {
    /// 全部 worker 等待写入页缓存的累计时间；内核限流脏页时会显著变大。
    write_wait_us: AtomicU64,
    longest_write_us: AtomicU64,
    syncs: AtomicU64,
    sync_us: AtomicU64,
    longest_sync_us: AtomicU64,
}

fn elapsed_us(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

impl DiskStats {
    pub(super) fn record_write(&self, started: Instant) {
        let us = elapsed_us(started);
        self.write_wait_us.fetch_add(us, Ordering::Relaxed);
        self.longest_write_us.fetch_max(us, Ordering::Relaxed);
    }

    fn record_sync(&self, started: Instant) {
        let us = elapsed_us(started);
        self.syncs.fetch_add(1, Ordering::Relaxed);
        self.sync_us.fetch_add(us, Ordering::Relaxed);
        self.longest_sync_us.fetch_max(us, Ordering::Relaxed);
    }
}

impl std::fmt::Display for DiskStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ms = |value: &AtomicU64| value.load(Ordering::Relaxed) / 1000;
        write!(
            f,
            "write_wait={}ms longest_write={}ms fsyncs={} fsync_total={}ms longest_fsync={}ms",
            ms(&self.write_wait_us),
            ms(&self.longest_write_us),
            self.syncs.load(Ordering::Relaxed),
            ms(&self.sync_us),
            ms(&self.longest_sync_us),
        )
    }
}

/// 抽干 worker 侧 durable 进度表，对照 coordinator 权威 `segments` 过滤后供批量落库。
///
/// - 未知 `seg_index` 或已 `Completed` 的条目丢弃（完成写由 worker 覆盖 fsync 后立即落库，
///   不走批量通道；Completed 后 dual-write 无意义且可能用旧水位回退）。
/// - 值钳制到 `seg.size()`，防止拆分收窄后的越界水位。
pub(super) fn take_durable_progress_rows(
    durable_progress: &StdMutex<HashMap<i32, i64>>,
    segments: &BTreeMap<i32, LiveSegment>,
) -> Vec<(i32, i64, i64)> {
    let pending = {
        let mut guard = durable_progress.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    let mut rows = Vec::with_capacity(pending.len());
    for (idx, bytes) in pending {
        let Some(seg) = segments.get(&idx) else {
            continue;
        };
        if seg.state == SegState::Completed {
            continue;
        }
        // (segment_index, downloaded_bytes, start_byte)——start_byte 供批量 WHERE 守卫。
        rows.push((idx, bytes.min(seg.size()).max(0), seg.start_byte));
    }
    rows
}

/// 启动时把比目标更长的旧临时文件截短。总大小缩小后分段按新总量重建，
/// [新总量, 旧总量) 留着上一版本的数据或预分配的零，成品会带陈旧尾部。
/// 仅用于 worker 启动之前：此时没有并发写；就地扩容只会变大，不走这里。
pub(super) async fn truncate_stale_tail(dest: &Path, target_len: u64) -> Result<(), DownloadError> {
    let file = match OpenOptions::new().write(true).open(dest).await {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if file.metadata().await?.len() > target_len {
        file.set_len(target_len).await?;
    }
    Ok(())
}

/// 把 `dest` 预分配/扩容到至少 `target_len` 字节（逻辑 EOF + 尽量物理分配）。
/// 已 `>= target_len` 时为 no-op。两处使用：
///   1. 下载启动时的整文件预分配（coordinator 第 2 步）；
///   2. 就地扩容（[`DownloadError::TrueSizeLarger`]）时延长临时文件——此时其它
///      worker 可能正持有各自句柄在低偏移写入：Windows 默认共享模式允许并发
///      SetEndOfFile 扩展，Linux fallocate 同理，均不影响进行中的写。
///
/// 平台策略：
/// - Linux:   fallocate(2) 分配真实磁盘块（不写零，近乎瞬时），避免
///   set_len()/ftruncate 稀疏文件导致的碎片化和延迟 ENOSPC。
/// - Windows: 先给文件打 NTFS sparse 标记（[`crate::bt_sparse::mark_sparse`]）再
///   SetEndOfFile 设置逻辑大小：非 sparse 文件在高偏移首次写入时 NTFS 会按
///   valid-data-length 语义同步零填充 `[VDL, offset)`，多段 worker 各自从
///   `k·N/n` 起写会造成数量级的写放大与周期性掉速。代价是磁盘不足不再于预分配
///   阶段暴露，而是在写入时以 ENOSPC/`ERROR_DISK_FULL` 上报（致命、不重试）。
///   打标记失败（FAT32/exFAT/网络盘等）才退回 FileAllocationInfo 物理预分配。
/// - 其它:    回退 set_len()。
pub(super) async fn preallocate_file_len(
    dest: &Path,
    target_len: u64,
    temp_file_guard: &TempFileGuard,
) -> Result<(), DownloadError> {
    let temp_file_guard = temp_file_guard.clone();
    #[cfg(target_os = "windows")]
    let dest_owned = dest.to_path_buf();
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dest)
        .await?;
    let current_len = file.metadata().await?.len();
    if current_len >= target_len {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let std_file = file.into_std().await;
        tokio::task::spawn_blocking(move || -> Result<(), DownloadError> {
            let _temp_file_guard = temp_file_guard;
            use std::os::unix::io::AsRawFd;
            let fd = std_file.as_raw_fd();
            // fallocate(fd, 0, 0, len): 预分配 [0, len) 范围的磁盘块，
            // 不写零，ext4/XFS/Btrfs 均支持，耗时 O(1)。
            // mode=0 同时将文件大小设为 max(当前大小, offset+len)。
            // fs2 0.4.3 的 posix_fallocate 会误读 errno，且 glibc 仿真
            // 不等价于 O_WRONLY/并发扩容下的内核 fallocate。
            let allocation_len = libc::off_t::try_from(target_len).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "allocation exceeds off_t")
            })?;
            // SAFETY: std_file 持有有效可写 fd；长度已检查为 off_t，调用不保留 fd。
            let ret = unsafe { libc::fallocate(fd, 0, 0, allocation_len) };
            if ret == 0 {
                return Ok(());
            }
            // fallocate 失败 — 检查是否为文件系统不支持
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw == libc::EOPNOTSUPP || raw == libc::ENOSYS {
                // tmpfs/NFS 等不支持 fallocate 的文件系统，回退到 ftruncate
                log_info!(
                    "[coordinator] fallocate 不支持 (errno={}), 回退到 ftruncate",
                    raw
                );
                std_file.set_len(target_len)?;
                Ok(())
            } else {
                // ENOSPC 等真实错误，直接上报（提前检测磁盘空间不足）
                Err(err.into())
            }
        })
        .await
        .map_err(|e| DownloadError::Other(format!("fallocate task panicked: {e}")))??;
    }
    #[cfg(target_os = "windows")]
    {
        let std_file = file.into_std().await;
        tokio::task::spawn_blocking(move || -> Result<(), DownloadError> {
            let _temp_file_guard = temp_file_guard;
            // Step 0: sparse 标记必须先于任何 set_len / 写入。失败只记日志，
            // 退回下方的物理预分配。
            let sparse = match crate::bt_sparse::mark_sparse(&dest_owned) {
                Ok(()) => true,
                Err(e) => {
                    log_info!("[coordinator] FSCTL_SET_SPARSE 失败，退回物理预分配: {}", e);
                    false
                }
            };
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::FILE_ALLOCATION_INFO;
            // fs2::allocate 额外查询 allocated_size/metadata 并合并分配与 EOF
            // 错误；不替换此处“分配失败仅记录、EOF 失败传播”的既有策略。
            let handle = std_file.as_raw_handle();
            // Step 1: sparse 不可用时尽量预留物理簇；失败记日志后继续设置 EOF，
            // 真正写入仍负责上报磁盘不足，不将后备分配错误混为 EOF 错误。
            if !sparse {
                let info = FILE_ALLOCATION_INFO {
                    AllocationSize: i64::try_from(target_len).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "allocation exceeds LARGE_INTEGER",
                        )
                    })?,
                };
                // SAFETY: std_file 持有有效可写句柄；info 是对应信息类的官方
                // 结构，正确对齐且大小匹配；同步调用不保留指针或句柄。
                let ret = unsafe {
                    windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle(
                        handle,
                        windows_sys::Win32::Storage::FileSystem::FileAllocationInfo,
                        &info as *const _ as *const core::ffi::c_void,
                        std::mem::size_of::<FILE_ALLOCATION_INFO>() as u32,
                    )
                };
                if ret == 0 {
                    // FAT32/exFAT/网络驱动器等不支持时仅记录日志，不中断
                    log_info!(
                        "[coordinator] SetFileInformationByHandle(FileAllocationInfo) 失败: {}",
                        std::io::Error::last_os_error()
                    );
                }
            }
            // Step 2: 设置逻辑 EOF——后续 seek+write 依赖此值
            std_file.set_len(target_len)?;
            Ok(())
        })
        .await
        .map_err(|e| DownloadError::Other(format!("prealloc task panicked: {e}")))??;
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let std_file = file.into_std().await;
        tokio::task::spawn_blocking(move || {
            let _temp_file_guard = temp_file_guard;
            std_file.set_len(target_len)
        })
        .await
        .map_err(|e| DownloadError::Other(format!("prealloc task panicked: {e}")))??;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Segment coverage validation
// ---------------------------------------------------------------------------

/// 已记账写入的最高文件偏移（不含）：各段 `start + downloaded` 的最大值。
/// GrowOnWrite 布局下合规续传文件至少有这么长。
pub(super) fn written_high_water(segments: &BTreeMap<i32, LiveSegment>) -> i64 {
    segments
        .values()
        .filter(|s| s.downloaded_bytes > 0)
        .map(|s| s.start_byte + s.downloaded_bytes)
        .max()
        .unwrap_or(0)
}

impl FileSyncGate {
    pub(super) fn new() -> Self {
        Self {
            inner: Arc::new(StdMutex::new(GateState {
                syncing: false,
                last_completed_start: None,
                failure: None,
            })),
            notify: Arc::new(Notify::new()),
            stats: Arc::default(),
        }
    }

    pub(super) fn stats(&self) -> &DiskStats {
        &self.stats
    }

    /// 最近一次已完成 fdatasync 的起始时刻。
    pub(super) fn last_completed_start(&self) -> Option<Instant> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_completed_start
    }

    /// 后台 fdatasync 的失败（若有）。
    pub(super) fn failure(&self) -> Option<std::io::Error> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failure
            .as_ref()
            .map(|(kind, message)| std::io::Error::new(*kind, message.clone()))
    }

    /// 非阻塞合并式 fdatasync：无在途 fsync、且距上次已完成 fsync 起始已满
    /// [`MIN_SYNC_GAP`]（或从未 fsync）时，在阻塞线程池发起一次整盘 fdatasync；
    /// 否则什么都不做。立即返回，结果经 [`Self::last_completed_start`] /
    /// [`Self::failure`] 观察。`file` 是同一文件的独立句柄（fdatasync 作用于 inode）。
    pub(super) fn kick_background(&self, file: &Arc<std::fs::File>) {
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.syncing
                || st
                    .last_completed_start
                    .is_some_and(|s| s.elapsed() < MIN_SYNC_GAP)
            {
                return;
            }
            st.syncing = true;
        }
        let gate = self.clone();
        let file = Arc::clone(file);
        tokio::task::spawn_blocking(move || {
            // 起始时刻记于 fdatasync 之前：它是「覆盖判据」的时刻锚点。
            let start = Instant::now();
            // panic 也必须清掉 `syncing`，否则 sync_covering 会永远等这次 fsync。
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::output::flush_data_blocking(&file)
            }))
            .unwrap_or_else(|_| Err(std::io::Error::other("background fdatasync panicked")));
            gate.stats.record_sync(start);
            // 先释放复制句柄再通知：Windows 上它与写入句柄共享同一文件对象，最后一个
            // 句柄关闭时 NTFS 会把修改时间刷成当前时间。若晚于完成期 apply_server_mtime
            // 才关闭，会覆盖服务器文件时间；等待者被唤醒前释放即排除该时序。
            drop(file);
            {
                let mut st = gate.inner.lock().unwrap_or_else(|e| e.into_inner());
                st.syncing = false;
                match res {
                    Ok(()) => st.last_completed_start = Some(start),
                    Err(error) => st.failure = Some((error.kind(), error.to_string())),
                }
            }
            gate.notify.notify_waiters();
        });
    }

    /// worker 收尾时刷盘。在途的后台刷盘要等它结束：它若失败，随后的刷盘仍会成功返回。
    pub(super) async fn sync_now(&self, file: &tokio::fs::File) -> std::io::Result<()> {
        self.sync_covering(file, Instant::now()).await.map(drop)
    }

    /// 覆盖式 fdatasync：返回的已完成 fdatasync 起始时刻 `S` **必须 ≥ `snap_t`**，
    /// 从而覆盖 `snap_t` 前完成的全部写入（其字节在调用前已落入 OS 页缓存）。
    ///
    /// # 正确性契约
    ///
    /// 调用方须先 `file.flush()` 把自己的 BufWriter 落入页缓存，再记下快照时刻
    /// `snap_t`，然后调用本方法。返回的 `S` 满足 `S >= snap_t`，故凡在 `snap_t`
    /// 之前完成的写入均已被该次（或之后的）fdatasync 持久化——调用方据此才可把
    /// 对应偏移写入 DB，维持 "DB 偏移 <= 已持久化字节" 不变式（BUG-COORD-FSYNC）。
    ///
    /// # 与 [`Self::kick_background`] 的差异
    ///
    /// 本方法**无视** [`MIN_SYNC_GAP`] 且同步等待：只要 `last_completed_start` 尚不
    /// 存在或 `< snap_t`，就必须亲自执行一次新的 fdatasync（或等待在途完成后重判）。
    /// 周期落库路径用 `kick_background` 在后台合并刷写；段完成等需要强一致覆盖的
    /// 路径用本方法。
    ///
    /// 并发完成者天然合并到同一次覆盖 fsync：若已有在途 sync，等待其结束后
    /// 重判；若其 `last_completed_start >= snap_t` 则直接复用，无需再刷。
    pub(super) async fn sync_covering(
        &self,
        file: &tokio::fs::File,
        snap_t: Instant,
    ) -> std::io::Result<Instant> {
        loop {
            // 决策阶段：持锁判断，绝不跨 .await 持锁。
            let do_sync = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                // 系统对同一打开文件只报告一次回写错误：之后的刷盘会成功返回，
                // 但丢失的页不会补写，任何段都不能再据此记为完成。
                if let Some((kind, message)) = &st.failure {
                    return Err(std::io::Error::new(*kind, message.clone()));
                }
                match st.last_completed_start {
                    // 已有覆盖 snap_t 的完成 fsync → 直接复用。
                    Some(s) if s >= snap_t => return Ok(s),
                    // 尚未覆盖，但已有一次在进行 → 等待其完成后重判。
                    _ if st.syncing => false,
                    // 尚未覆盖且无在途 → 无视 MIN_SYNC_GAP，由本调用执行。
                    _ => {
                        st.syncing = true;
                        true
                    }
                }
            };

            if do_sync {
                // my_start 记于 fdatasync 之前：它是"覆盖判据"的时刻锚点。
                // 调用契约保证 snap_t 取于本方法之前，故 my_start >= snap_t。
                let my_start = Instant::now();
                let res = crate::output::flush_data(file).await;
                self.stats.record_sync(my_start);
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.syncing = false;
                    match &res {
                        Ok(()) => st.last_completed_start = Some(my_start),
                        Err(error) => st.failure = Some((error.kind(), error.to_string())),
                    }
                }
                self.notify.notify_waiters();
                res?;
                return Ok(my_start);
            }

            // 等待在途 fsync 完成后重判。带 50ms 兜底以规避 notify TOCTOU
            // （与 sync_if_stale / speed_limiter 相同处理）。
            tokio::select! {
                biased;
                () = self.notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 系统只报告一次回写错误：后台刷盘失败后，再次刷盘会成功，但丢掉的页没有补写。
    #[tokio::test]
    async fn a_failed_background_sync_is_never_covered_by_a_later_one() -> std::io::Result<()> {
        let path = std::env::temp_dir().join(format!("fluxdown-sync-{}", uuid::Uuid::new_v4()));
        let file = tokio::fs::File::create(&path).await?;
        let gate = FileSyncGate::new();
        gate.inner.lock().unwrap_or_else(|e| e.into_inner()).failure =
            Some((std::io::ErrorKind::StorageFull, "no space".to_owned()));
        let full = Err(std::io::ErrorKind::StorageFull);
        let covered = gate.sync_covering(&file, Instant::now()).await;
        assert_eq!(covered.map(drop).map_err(|error| error.kind()), full);
        let synced = gate.sync_now(&file).await;
        assert_eq!(synced.map_err(|error| error.kind()), full);
        drop(file);
        std::fs::remove_file(&path)
    }
}
