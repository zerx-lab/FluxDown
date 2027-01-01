//! 本机可以共享的文件。只用下载目录里的原文件，另存一份约为文件 0.4% 大小的校验索引，
//! 因此重启之后不必重读文件。文件被移动、修改或删除后不再共享。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fluxlink_proto::control::ContentId;
use fluxlink_proto::ticket::ContentBinding;
use fluxlink_xfer::{FileSeed, XferError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::resource::Resource;
use crate::{private, unix_now};

#[cfg(test)]
mod tests;

const FILE: &str = "shared.json";
/// 最多共享这么多个文件，新的替换最旧的。
const MOST: usize = 64;

/// 还没有放行的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) resource: Resource,
    pub(crate) content: ContentId,
    /// 还没有上报；为 `false` 时已经报过，等待放行。
    pub(crate) unreported: bool,
}

/// 与建索引时相比，文件现在怎样。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Same,
    /// 被修改、移动或删除，不会再恢复。
    Changed,
    /// 所在的磁盘或目录此刻不在，例如移动硬盘被拔下。
    Unavailable,
}

/// 一个可以共享的文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    path: PathBuf,
    total_bytes: u64,
    /// 建索引时的修改时间，自 Unix 纪元起。
    modified: Duration,
    root: [u8; 32],
    /// 控制面放行之后才有；没有时还不能公告。
    mapping: Option<[u8; 16]>,
    resource: Resource,
    unreported: bool,
    added: i64,
}

impl Item {
    fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(&self.path)
    }

    const fn content(&self) -> ContentId {
        ContentId {
            blake3_root_hash: self.root,
            total_bytes: self.total_bytes,
        }
    }

    fn binding(&self) -> Option<ContentBinding> {
        Some(ContentBinding {
            content_id: self.content(),
            mapping_id: self.mapping?,
        })
    }

    /// 访问磁盘，调用时不得持有锁。
    fn found(&self) -> Found {
        match std::fs::metadata(&self.path) {
            Ok(now) if now.len() == self.total_bytes => match modified(&now) {
                Ok(at) if at == self.modified => Found::Same,
                Ok(_) => Found::Changed,
                Err(_) => Found::Unavailable,
            },
            Ok(_) => Found::Changed,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && self.path.parent().is_some_and(Path::is_dir) =>
            {
                Found::Changed
            }
            Err(_) => Found::Unavailable,
        }
    }
}

fn modified(metadata: &std::fs::Metadata) -> io::Result<Duration> {
    let since = metadata.modified()?.duration_since(UNIX_EPOCH);
    Ok(since.unwrap_or_default())
}

pub(crate) struct Shelf {
    dir: PathBuf,
    items: Mutex<Vec<Item>>,
    removals_pending: AtomicBool,
    /// 正在使用的；最后一个会话结束后关闭文件，不妨碍用户弹出磁盘。
    open: Mutex<HashMap<ContentId, Weak<FileSeed>>>,
    /// 一次只建一个索引，见 [`Self::turn`]。
    building: tokio::sync::Mutex<()>,
    /// 正在建立的索引。
    staging: Arc<Mutex<HashSet<PathBuf>>>,
    /// 共享的文件每次变化后加一；正在上传的会话据此停下。
    revision: watch::Sender<u64>,
}

/// 除打开以外，各方法都会读写磁盘，在异步环境里须放进 `spawn_blocking`。
impl Shelf {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        let index = dir.join("index");
        private::create_dir(&index)?;
        let items: Vec<Item> = match std::fs::read(dir.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let shelf = Self {
            dir: dir.to_owned(),
            items: Mutex::new(items),
            removals_pending: AtomicBool::new(false),
            open: Mutex::default(),
            building: tokio::sync::Mutex::default(),
            staging: Arc::default(),
            revision: watch::Sender::new(0),
        };
        shelf.sweep()?;
        Ok(shelf)
    }

    fn items(&self) -> MutexGuard<'_, Vec<Item>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn index_path(&self, root: &[u8; 32]) -> PathBuf {
        use std::fmt::Write as _;
        let mut name = String::with_capacity(root.len() * 2);
        for byte in root {
            if write!(name, "{byte:02x}").is_err() {
                break;
            }
        }
        self.dir.join("index").join(name)
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    pub(crate) fn revision(&self) -> u64 {
        *self.revision.borrow()
    }

    pub(crate) fn invalidate(&self) {
        self.revision.send_modify(|revision| *revision += 1);
    }

    /// 不访问磁盘。与 `oldest_kept` 一致，保留期的最后一秒仍可供给。
    pub(crate) fn available_for(
        &self,
        binding: ContentBinding,
        retention_secs: i64,
    ) -> Option<Duration> {
        let items = self.items();
        let item = items.iter().find(|item| item.binding() == Some(binding))?;
        if retention_secs == 0 {
            return Some(Duration::MAX);
        }
        let until = item.added.saturating_add(retention_secs).saturating_add(1);
        let until = Duration::from_secs(u64::try_from(until).ok()?);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        until.checked_sub(now).filter(|left| !left.is_zero())
    }

    pub(crate) fn can_renew(&self, revision: u64, retention_secs: i64, ready: usize) -> bool {
        let items = self.items();
        if self.revision() != revision {
            return false;
        }
        let oldest = oldest_kept(retention_secs);
        let mut mapped = 0;
        for item in items.iter() {
            if item.added < oldest {
                return false;
            }
            mapped += usize::from(item.mapping.is_some());
        }
        mapped == ready
    }

    /// 删除没有对应文件的索引，正在建立的除外。
    fn sweep(&self) -> io::Result<()> {
        let items = self.items();
        let kept: Vec<PathBuf> = items
            .iter()
            .map(|item| self.index_path(&item.root))
            .collect();
        for entry in std::fs::read_dir(self.dir.join("index"))? {
            let path = entry?.path();
            if !kept.contains(&path) && !staging(&self.staging).contains(&path) {
                private::remove_if_exists(&path)?;
            }
        }
        Ok(())
    }

    /// 先存盘再生效，因此失败时重试仍会写盘。
    fn replace(&self, items: &mut Vec<Item>, next: Vec<Item>) -> io::Result<()> {
        private::store(&self.dir.join(FILE), &serde_json::to_vec(&next)?)?;
        *items = next;
        self.invalidate();
        Ok(())
    }

    /// 轮到建立下一个索引。
    pub(crate) async fn turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.building.lock().await
    }

    /// 准备为一个文件建立索引。`mapping` 未知时先不公告，留待上报。
    pub(crate) fn draft(
        &self,
        path: PathBuf,
        resource: Resource,
        mapping: Option<ContentBinding>,
    ) -> io::Result<Draft> {
        // 随机的名称：同一目录先后的两个实例、进程号重复的两次运行都互不影响。
        let mut name = [0; 8];
        getrandom::fill(&mut name).map_err(io::Error::other)?;
        let name = format!("new-{:016x}", u64::from_ne_bytes(name));
        let staged = Staged {
            path: self.dir.join("index").join(name),
            staging: Arc::clone(&self.staging),
        };
        staging(&self.staging).insert(staged.path.clone());
        Ok(Draft {
            staged,
            path,
            resource,
            mapping,
        })
    }

    /// 共享一个建好索引的文件，返回它的内容。`wanted` 为 `false` 时放弃，不留下任何记录。
    pub(crate) fn add(&self, built: Built, wanted: &dyn Fn() -> bool) -> io::Result<ContentId> {
        let added = self.accept(built, wanted);
        if added.is_err() {
            self.sweep()?;
        }
        added
    }

    fn accept(&self, built: Built, wanted: &dyn Fn() -> bool) -> io::Result<ContentId> {
        let Built {
            staged,
            path,
            resource,
            mapping,
            modified,
            content,
        } = built;
        let mut items = self.items();
        // 持锁判断：[`Self::clear`] 之后不会再出现之前的文件。
        if !wanted() {
            return Err(io::Error::other("sharing was turned off"));
        }
        // 持锁改名：[`Self::sweep`] 不会在它列入之前把它当作多余的删掉。
        std::fs::rename(&staged.path, self.index_path(&content.blake3_root_hash))?;
        let mut next = items.clone();
        next.retain(|item| item.path != path && item.root != content.blake3_root_hash);
        next.push(Item {
            path,
            total_bytes: content.total_bytes,
            modified,
            root: content.blake3_root_hash,
            mapping: mapping.map(|known| known.mapping_id),
            resource,
            unreported: mapping.is_none(),
            added: unix_now(),
        });
        next.drain(..next.len().saturating_sub(MOST));
        self.replace(&mut items, next)?;
        drop(items);
        self.sweep()?;
        Ok(content)
    }

    /// 已经上报；`mapping` 非空时控制面也放行了这个内容。
    pub(crate) fn reported(&self, content: ContentId, mapping: Option<[u8; 16]>) -> io::Result<()> {
        let mut items = self.items();
        let mut next = items.clone();
        for item in next.iter_mut().filter(|item| item.content() == content) {
            item.unreported = false;
            item.mapping = mapping.or(item.mapping);
        }
        self.replace(&mut items, next)
    }

    /// 还没有放行的文件。
    pub(crate) fn pending(&self) -> Vec<Pending> {
        let items = self.items();
        let pending = items.iter().filter(|item| item.mapping.is_none());
        pending
            .map(|item| Pending {
                resource: item.resource.clone(),
                content: item.content(),
                unreported: item.unreported,
            })
            .collect()
    }

    /// 此刻共享的文件，按所在目录分开，还没有看磁盘。
    /// 超过 `retention_secs`（`0` = 不限）的不再共享。
    pub(crate) fn listed(&self, retention_secs: i64) -> BTreeMap<PathBuf, Listed> {
        let oldest = oldest_kept(retention_secs);
        let mut listed = BTreeMap::new();
        for item in self.items().iter() {
            let here = listed.entry(item.dir().to_owned());
            let here = here.or_insert_with(|| Listed {
                items: Vec::new(),
                oldest,
            });
            here.items.push(item.clone());
        }
        listed
    }

    pub(crate) fn discard(&self, gone: &Gone) -> io::Result<()> {
        self.retain(|item| !gone.0.contains(item))
    }

    /// 控制面不再接受这些映射。
    pub(crate) fn reject(&self, mappings: &[[u8; 16]]) -> io::Result<()> {
        self.retain(|item| {
            item.mapping
                .is_none_or(|mapping| !mappings.contains(&mapping))
        })
    }

    /// 不再共享这个内容。
    pub(crate) fn forget(&self, content: ContentId) -> io::Result<()> {
        self.retain(|item| item.content() != content)
    }

    /// 不再共享任何文件，也不留下它们的记录。
    pub(crate) fn clear(&self) -> io::Result<()> {
        self.retain(|_| false)
    }

    fn retain(&self, keep: impl Fn(&Item) -> bool) -> io::Result<()> {
        let mut items = self.items();
        let count = items.len();
        items.retain(keep);
        if items.len() != count {
            // 先撤销授权。存盘失败也不能让旧清单继续公告或上传。
            self.removals_pending.store(true, Ordering::Release);
            self.invalidate();
        }
        drop(items);
        self.flush_removals()
    }

    pub(crate) fn flush_removals(&self) -> io::Result<()> {
        if !self.removals_pending.load(Ordering::Acquire) {
            return Ok(());
        }
        let items = self.items();
        private::store(&self.dir.join(FILE), &serde_json::to_vec(&*items)?)?;
        self.removals_pending.store(false, Ordering::Release);
        drop(items);
        self.sweep()
    }

    /// 找到一个正在共享的文件，还没有看磁盘。
    pub(crate) fn locate(&self, binding: ContentBinding) -> Option<Located> {
        let item = {
            let items = self.items();
            let mut items = items.iter();
            items.find(|item| item.binding() == Some(binding))?.clone()
        };
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|_, seed| seed.strong_count() > 0);
        Some(Located {
            index: self.index_path(&item.root),
            opened: open.get(&item.content()).and_then(Weak::upgrade),
            item,
        })
    }

    /// 各会话共用一个打开的文件：同时打开的，都改用先登记的那一个。
    pub(crate) fn keep(&self, seed: Arc<FileSeed>) -> Arc<FileSeed> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(earlier) = open.get(&seed.content_id()).and_then(Weak::upgrade) {
            return earlier;
        }
        open.insert(seed.content_id(), Arc::downgrade(&seed));
        seed
    }
}

/// 写了一半或还没有用上的索引，丢弃时删除。
struct Staged {
    path: PathBuf,
    staging: Arc<Mutex<HashSet<PathBuf>>>,
}

fn staging(names: &Mutex<HashSet<PathBuf>>) -> MutexGuard<'_, HashSet<PathBuf>> {
    names.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Err(error) = private::remove_if_exists(&self.path) {
            tracing::warn!(%error, "an unfinished index was not removed");
        }
        staging(&self.staging).remove(&self.path);
    }
}

// 用户的文件可能在网络磁盘上，断开时很久才应答：以下各项访问它们，不借用 [`Shelf`]，
// 节点因此不必等它们就能关闭。

/// 将要建立索引的文件。
pub(crate) struct Draft {
    staged: Staged,
    path: PathBuf,
    resource: Resource,
    mapping: Option<ContentBinding>,
}

/// 已经建好、还没有开始共享的索引。
pub(crate) struct Built {
    staged: Staged,
    path: PathBuf,
    resource: Resource,
    mapping: Option<ContentBinding>,
    modified: Duration,
    content: ContentId,
}

impl Draft {
    /// 读一遍文件并建立索引。`wanted` 变为 `false` 时尽快放弃。
    pub(crate) fn build(self, wanted: &dyn Fn() -> bool) -> io::Result<Built> {
        let Self {
            staged,
            path,
            resource,
            mapping,
        } = self;
        let file = File::open(&path)?;
        let found = file.metadata()?;
        if found.len() != resource.total_bytes() {
            return Err(io::Error::other("the file no longer has its original size"));
        }
        let modified = modified(&found)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let index = options.open(&staged.path)?;
        let written = index.try_clone()?;
        let content = FileSeed::create(file, index, &|| !wanted())
            .map_err(io::Error::other)?
            .content_id();
        if mapping.is_some_and(|known| known.content_id != content) {
            return Err(io::Error::other("the file differs from the known content"));
        }
        // 记录先于索引落盘的话，断电之后会公告一个打不开的文件。
        written.sync_all()?;
        Ok(Built {
            staged,
            path,
            resource,
            mapping,
            modified,
            content,
        })
    }
}

fn oldest_kept(retention_secs: i64) -> i64 {
    match retention_secs {
        0 => i64::MIN,
        secs => unix_now().saturating_sub(secs),
    }
}

/// 一个目录里共享的文件。
pub(crate) struct Listed {
    items: Vec<Item>,
    oldest: i64,
}

/// 不再共享的文件。
pub(crate) struct Gone(Vec<Item>);

impl Gone {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Listed {
    /// 看一遍磁盘：可以公告的内容，以及已经过期或变化的。
    pub(crate) fn look(self) -> (Vec<ContentBinding>, Gone) {
        let (mut ready, mut gone) = (Vec::new(), Vec::new());
        for item in self.items {
            if item.added < self.oldest {
                gone.push(item);
                continue;
            }
            match item.found() {
                Found::Changed => gone.push(item),
                Found::Same => ready.extend(item.binding()),
                Found::Unavailable => {}
            }
        }
        (ready, Gone(gone))
    }
}

pub(crate) struct IndexLost;

pub(crate) struct Located {
    item: Item,
    index: PathBuf,
    opened: Option<Arc<FileSeed>>,
}

impl Located {
    pub(crate) fn dir(&self) -> &Path {
        self.item.dir()
    }

    /// 已经变化时为 `None`；索引不在时为错误，这个文件再也打不开。
    pub(crate) fn open(self) -> Result<Option<Arc<FileSeed>>, IndexLost> {
        // 删除一个打开着的文件不影响它的句柄，因此每次都看路径。
        if self.item.found() != Found::Same {
            return Ok(None);
        }
        if self.opened.is_some() {
            return Ok(self.opened);
        }
        if matches!(self.index.try_exists(), Ok(false)) {
            return Err(IndexLost);
        }
        let opened = (|| {
            let index = File::open(&self.index)?;
            FileSeed::reopen(File::open(&self.item.path)?, self.item.content(), index)
        })();
        Ok(opened
            .inspect_err(|error: &XferError| {
                tracing::debug!(%error, "a shared file could not be opened");
            })
            .ok()
            .map(Arc::new))
    }
}
