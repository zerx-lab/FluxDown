//! 窗口存储：librqbit `TorrentStorage` 的实现，把种子字节空间切进「文件 + 上传分片」暂存文件。
//!
//! - 要上传的文件按分片落到 `<root>/<文件序号>/<分片号>`：分片的全部 piece 校验通过，这个文件就是可直接
//!   上传的完整分片，传完即删（[`Store::release_part`]）。
//! - 不上传的字节（未选 / 服务端已有的文件或分片，只会因与要上传的分片同处一个 piece 而被写到）落到
//!   `<root>/scratch/<piece>`，piece 校验通过后即可删（[`Store::forget_scratch`]）。
//! - padding 文件不落盘，读出来恒为 0。
//! - 读不到的字节（文件不存在 / 比读取范围短）按 0 填充：会话跳过初始校验（不读盘），运行中只有校验刚写完的
//!   piece 才读，被删掉的数据只会让该 piece 校验失败、重新下载，不会让 librqbit 把种子判成致命错误。
//! - 已上传删除的分片之后的写入直接丢弃（它的 piece 都已校验通过，不会再被下载）。

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata, ValidPieceIndex};
use tokio::sync::mpsc::UnboundedSender;

use super::geometry::{TorrentGeometry, part_at};

/// 一个文件怎么落盘（按种子内文件序号给出，padding 文件给什么都按 padding 处理）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileRoute {
    /// 要上传：按 `part_bytes` 切成分片暂存文件；`skip` 里的分片（服务端已有）不落分片文件。
    Parts { part_bytes: u64, skip: Vec<u32> },
    /// 不上传。
    Scratch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// 不落分片文件，字节进 piece 草稿。
    Scratch,
    /// 已上传并删除：之后的写入丢弃。
    Released,
}

enum Route {
    Parts {
        part_bytes: u64,
        fates: HashMap<u32, Fate>,
    },
    Scratch,
    Padding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Slot {
    Part { file: u32, number: u32 },
    Scratch { piece: u32 },
}

/// 一次读写落到哪里：`slot` 内偏移 `pos`，对应调用方缓冲的 `[from, to)`。
struct Segment {
    slot: Option<Slot>,
    pos: u64,
    from: usize,
    to: usize,
}

/// 一个种子的窗口存储状态，librqbit 的存储实例与驱动方共享。
pub(crate) struct Store {
    root: PathBuf,
    geometry: TorrentGeometry,
    /// 每个文件的落盘路由。写入 / 读取全程持读锁，改路由（释放、放弃）持写锁：
    /// 改完之后不会再有按旧路由进行中的写入（否则可能把刚删掉的文件重新建出来）。
    routes: RwLock<Vec<Route>>,
    handles: Mutex<HashMap<Slot, Arc<File>>>,
    completed: UnboundedSender<u32>,
}

impl Store {
    pub(crate) fn new(
        root: PathBuf,
        geometry: TorrentGeometry,
        routes: Vec<FileRoute>,
        completed: UnboundedSender<u32>,
    ) -> io::Result<Self> {
        if routes.len() != geometry.files().len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} file routes given, the torrent has {} files",
                    routes.len(),
                    geometry.files().len()
                ),
            ));
        }
        let routes = routes
            .into_iter()
            .zip(geometry.files())
            .map(|(route, file)| match route {
                _ if file.padding => Route::Padding,
                FileRoute::Parts { part_bytes, skip } if part_bytes > 0 => Route::Parts {
                    part_bytes,
                    fates: skip
                        .into_iter()
                        .map(|number| (number, Fate::Scratch))
                        .collect(),
                },
                FileRoute::Parts { .. } | FileRoute::Scratch => Route::Scratch,
            })
            .collect();
        Ok(Self {
            root,
            geometry,
            routes: RwLock::new(routes),
            handles: Mutex::new(HashMap::new()),
            completed,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn geometry(&self) -> &TorrentGeometry {
        &self.geometry
    }

    /// 分片暂存文件的路径（分片的全部 piece 校验通过后，它就是完整的分片内容）。
    pub(crate) fn part_path(&self, file: u32, number: u32) -> PathBuf {
        self.slot_path(Slot::Part { file, number })
    }

    fn slot_path(&self, slot: Slot) -> PathBuf {
        match slot {
            Slot::Part { file, number } => {
                self.root.join(file.to_string()).join(number.to_string())
            }
            Slot::Scratch { piece } => self.root.join("scratch").join(piece.to_string()),
        }
    }

    /// 分片已上传：删除暂存文件，之后落到它的写入丢弃。
    pub(crate) fn release_part(&self, file: u32, number: u32) -> io::Result<()> {
        let mut routes = self.routes.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(Route::Parts { fates, .. }) = usize::try_from(file)
            .ok()
            .and_then(|idx| routes.get_mut(idx))
        {
            fates.insert(number, Fate::Released);
        }
        self.drop_slot(Slot::Part { file, number })
    }

    /// 文件不再上传（被跳过）：删除它全部的分片暂存文件，之后它的字节进 piece 草稿。
    pub(crate) fn abandon_file(&self, file: u32) -> io::Result<()> {
        let mut routes = self.routes.write().unwrap_or_else(PoisonError::into_inner);
        let Some(route) = usize::try_from(file)
            .ok()
            .and_then(|idx| routes.get_mut(idx))
        else {
            return Ok(());
        };
        if !matches!(route, Route::Parts { .. }) {
            return Ok(());
        }
        *route = Route::Scratch;
        self.lock_handles()
            .retain(|slot, _| !matches!(slot, Slot::Part { file: f, .. } if *f == file));
        match std::fs::remove_dir_all(self.root.join(file.to_string())) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// piece 已校验通过：它的草稿（不上传的那部分字节）不再需要。
    pub(crate) fn forget_scratch(&self, piece: u32) -> io::Result<()> {
        self.drop_slot(Slot::Scratch { piece })
    }

    /// 种子正在移除：之后的写入一律丢弃、读出恒为 0，已打开的句柄全部关闭。持写锁改路由，返回时已没有进行中的
    /// 写入，调用方随后删除暂存目录不会被迟到的写入重新建出来。
    pub(crate) fn close(&self) {
        let mut routes = self.routes.write().unwrap_or_else(PoisonError::into_inner);
        routes.fill_with(|| Route::Padding);
        self.lock_handles().clear();
    }

    fn drop_slot(&self, slot: Slot) -> io::Result<()> {
        self.lock_handles().remove(&slot);
        match std::fs::remove_file(self.slot_path(slot)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn lock_handles(&self) -> std::sync::MutexGuard<'_, HashMap<Slot, Arc<File>>> {
        self.handles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 打开（`create` 时按需创建）一个暂存文件；不创建且不存在时为 `None`。
    fn handle(&self, slot: Slot, create: bool) -> io::Result<Option<Arc<File>>> {
        let mut handles = self.lock_handles();
        if let Some(file) = handles.get(&slot) {
            return Ok(Some(Arc::clone(file)));
        }
        let path = self.slot_path(slot);
        if create && let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .open(&path);
        match opened {
            Ok(file) => {
                let file = Arc::new(file);
                handles.insert(slot, Arc::clone(&file));
                Ok(Some(file))
            }
            Err(error) if !create && error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// 把文件 `file` 内 `[offset, offset + len)` 按分片 / piece 边界切段并定位。
    fn segments(
        &self,
        routes: &[Route],
        file: usize,
        offset: u64,
        len: usize,
    ) -> anyhow::Result<Vec<Segment>> {
        let route = routes
            .get(file)
            .ok_or_else(|| anyhow::anyhow!("file {file} is not in the torrent"))?;
        let file_id = u32::try_from(file)?;
        let piece_length = self.geometry.piece_length();
        let mut segments = Vec::new();
        let mut from = 0usize;
        while from < len {
            let pos = offset + u64::try_from(from)?;
            let rest = u64::try_from(len - from)?;
            let (piece, in_piece) = self.geometry.piece_at(file_id, pos).ok_or_else(|| {
                anyhow::anyhow!("offset {pos} of file {file} is outside the torrent")
            })?;
            let mut step = rest.min(piece_length - in_piece);
            let scratch = (Some(Slot::Scratch { piece }), in_piece);
            let (slot, slot_pos) = match route {
                Route::Padding => (None, 0),
                Route::Scratch => scratch,
                Route::Parts { part_bytes, fates } => {
                    let (number, in_part) = part_at(pos, *part_bytes)
                        .ok_or_else(|| anyhow::anyhow!("offset {pos} has no part"))?;
                    step = step.min(part_bytes - in_part);
                    match fates.get(&number) {
                        None => (
                            Some(Slot::Part {
                                file: file_id,
                                number,
                            }),
                            in_part,
                        ),
                        Some(Fate::Scratch) => scratch,
                        Some(Fate::Released) => (None, 0),
                    }
                }
            };
            let to = from + usize::try_from(step)?;
            segments.push(Segment {
                slot,
                pos: slot_pos,
                from,
                to,
            });
            from = to;
        }
        Ok(segments)
    }

    fn read(&self, file: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let routes = self.routes.read().unwrap_or_else(PoisonError::into_inner);
        for segment in self.segments(&routes, file, offset, buf.len())? {
            let Some(target) = buf.get_mut(segment.from..segment.to) else {
                anyhow::bail!("segment out of the read buffer");
            };
            match segment.slot {
                Some(slot) => match self.handle(slot, false)? {
                    Some(handle) => read_zero_fill(&handle, segment.pos, target)?,
                    None => target.fill(0),
                },
                None => target.fill(0),
            }
        }
        Ok(())
    }

    fn write(&self, file: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        let routes = self.routes.read().unwrap_or_else(PoisonError::into_inner);
        for segment in self.segments(&routes, file, offset, buf.len())? {
            let Some(slot) = segment.slot else {
                continue;
            };
            let Some(source) = buf.get(segment.from..segment.to) else {
                anyhow::bail!("segment out of the write buffer");
            };
            let Some(handle) = self.handle(slot, true)? else {
                anyhow::bail!("staging file for {slot:?} could not be created");
            };
            write_all_at(&handle, segment.pos, source)?;
        }
        Ok(())
    }
}

/// 定位读，读到文件末尾之后的部分按 0 填充。
fn read_zero_fill(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    let mut done = 0usize;
    while done < buf.len() {
        let at = offset + done as u64;
        let Some(rest) = buf.get_mut(done..) else {
            break;
        };
        let n = match read_at(file, rest, at) {
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if n == 0 {
            rest.fill(0);
            break;
        }
        done += n;
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
fn write_all_at(file: &File, offset: u64, buf: &[u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, offset: u64, buf: &[u8]) -> io::Result<()> {
    let mut done = 0usize;
    while let Some(rest) = buf.get(done..).filter(|rest| !rest.is_empty()) {
        let n = std::os::windows::fs::FileExt::seek_write(file, rest, offset + done as u64)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short write"));
        }
        done += n;
    }
    Ok(())
}

/// librqbit 的存储工厂：给它要建的种子返回共享 [`Store`] 的存储实例。
#[derive(Clone)]
pub(crate) struct WindowStorageFactory {
    store: Arc<Store>,
}

impl WindowStorageFactory {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self { store }
    }
}

impl StorageFactory for WindowStorageFactory {
    type Storage = WindowStorage;

    fn create(
        &self,
        _shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<WindowStorage> {
        // 布局由驱动方从同一份种子字节算出；对不上说明喂错了种子，不能按错位的路由落盘。
        let files = self.store.geometry.files();
        let same =
            metadata.file_infos.len() == files.len()
                && metadata.file_infos.iter().zip(files).all(|(info, file)| {
                    info.offset_in_torrent == file.offset && info.len == file.len
                });
        if !same {
            anyhow::bail!("window storage layout does not match the torrent");
        }
        Ok(WindowStorage {
            store: Arc::clone(&self.store),
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

/// librqbit 持有的存储实例。
pub(crate) struct WindowStorage {
    store: Arc<Store>,
}

impl TorrentStorage for WindowStorage {
    fn init(
        &mut self,
        _shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.store.root)?;
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.store.read(file_id, offset, buf)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.store.write(file_id, offset, buf)
    }

    fn remove_file(&self, _file_id: usize, _filename: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn remove_directory_if_empty(&self, _path: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn ensure_file_length(&self, _file_id: usize, _length: u64) -> anyhow::Result<()> {
        Ok(())
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(WindowStorage {
            store: Arc::clone(&self.store),
        }))
    }

    fn on_piece_completed(&self, piece_index: ValidPieceIndex) -> anyhow::Result<()> {
        // 校验线程上调用：只投递、不阻塞。接收方已退出说明种子正在移除，没人再关心。
        if self.store.completed.send(piece_index.get()).is_err() {
            tracing::debug!(
                piece = piece_index.get(),
                "window torrent gone; piece completion dropped"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::geometry::GeoFile;
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown-bt-window-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// piece 8 字节；文件 0 = 20 字节（分片 6 字节，第 2 片服务端已有）、文件 1 = padding 4 字节、文件 2 = 8 字节不上传。
    fn store(root: &Path) -> (Store, tokio::sync::mpsc::UnboundedReceiver<u32>) {
        let geometry = TorrentGeometry::new(
            8,
            4,
            vec![
                GeoFile {
                    offset: 0,
                    len: 20,
                    padding: false,
                },
                GeoFile {
                    offset: 20,
                    len: 4,
                    padding: true,
                },
                GeoFile {
                    offset: 24,
                    len: 8,
                    padding: false,
                },
            ],
        )
        .expect("geometry");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let store = Store::new(
            root.to_path_buf(),
            geometry,
            vec![
                FileRoute::Parts {
                    part_bytes: 6,
                    skip: vec![2],
                },
                FileRoute::Parts {
                    part_bytes: 6,
                    skip: Vec::new(),
                },
                FileRoute::Scratch,
            ],
            tx,
        )
        .expect("store");
        (store, rx)
    }

    #[test]
    fn writes_split_into_parts_and_scratch_and_read_back() {
        let root = temp_root("split");
        let (store, _rx) = store(&root);
        let data: Vec<u8> = (1..=20).collect();
        store.write(0, 0, &data).expect("write file 0");
        store
            .write(1, 0, &[9; 4])
            .expect("padding write is dropped");
        store.write(2, 0, &[7; 8]).expect("write file 2");

        assert_eq!(
            std::fs::read(store.part_path(0, 1)).expect("part 1"),
            data[0..6]
        );
        assert_eq!(
            std::fs::read(store.part_path(0, 3)).expect("part 3"),
            data[12..18]
        );
        assert_eq!(
            std::fs::read(store.part_path(0, 4)).expect("part 4"),
            data[18..20]
        );
        // 第 2 片服务端已有：字节进 piece 草稿（piece 0 的 6..8、piece 1 的 0..4）。
        assert!(!store.part_path(0, 2).exists());
        assert_eq!(
            std::fs::read(root.join("scratch/0")).expect("scratch 0"),
            vec![0, 0, 0, 0, 0, 0, 7, 8]
        );
        assert!(!root.join("1").exists());
        assert_eq!(
            std::fs::read(root.join("scratch/3")).expect("scratch 3"),
            vec![7; 8]
        );

        let mut back = vec![0u8; 20];
        store.read(0, 0, &mut back).expect("read file 0");
        assert_eq!(back, data);
        let mut pad = vec![1u8; 4];
        store.read(1, 0, &mut pad).expect("read padding");
        assert_eq!(pad, vec![0; 4]);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn missing_or_released_data_reads_as_zeros_and_late_writes_are_dropped() {
        let root = temp_root("release");
        let (store, _rx) = store(&root);
        let mut buf = vec![5u8; 10];
        store.read(0, 0, &mut buf).expect("read before any write");
        assert_eq!(buf, vec![0; 10]);

        store.write(0, 0, &[3; 6]).expect("write part 1");
        store.release_part(0, 1).expect("release part 1");
        assert!(!store.part_path(0, 1).exists());
        store.write(0, 0, &[4; 6]).expect("late write");
        assert!(!store.part_path(0, 1).exists());

        store.write(0, 12, &[6; 6]).expect("write part 3");
        store.abandon_file(0).expect("abandon file 0");
        assert!(!root.join("0").exists());
        // 放弃后的字节进草稿，读写一致。
        store.write(0, 12, &[8; 6]).expect("write after abandon");
        let mut back = vec![0u8; 6];
        store.read(0, 12, &mut back).expect("read after abandon");
        assert_eq!(back, vec![8; 6]);
        store.forget_scratch(1).expect("forget scratch");
        assert!(!root.join("scratch/1").exists());
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn route_count_must_match_the_torrent() {
        let geometry = TorrentGeometry::new(
            8,
            1,
            vec![GeoFile {
                offset: 0,
                len: 8,
                padding: false,
            }],
        )
        .expect("geometry");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(Store::new(PathBuf::from("x"), geometry, Vec::new(), tx).is_err());
    }
}
