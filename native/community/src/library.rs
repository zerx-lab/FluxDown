//! 本机各个账号的目录：同一个目录只打开一份记录，也只有一个节点在写。

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use fluxlink_path::community::CommunityGuard;

use crate::keys::KeyRing;
use crate::limits::Usage;
use crate::records::Rejected;
use crate::reports::Outbox;

const UPLOADED: &str = "uploaded.json";

/// 一个账号的记录。节点重开、退出后重新登录都沿用同一份，引擎还在用的文件写入的结果才不会丢。
pub struct Books {
    pub(crate) rejected: Rejected,
    pub(crate) outbox: Arc<Outbox>,
    /// 节点持有到它的任务全部结束。关闭有时限，超时之后旧节点仍可能写盘。
    pub(crate) lease: Arc<tokio::sync::Mutex<()>>,
    /// 最近一个节点的。旧节点的不再收到新的吊销。
    keys: Mutex<Option<Arc<KeyRing>>>,
}

impl Books {
    /// 会读磁盘。
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            rejected: Rejected::open(dir)?,
            outbox: Arc::new(Outbox::open(dir)),
            lease: Arc::default(),
            keys: Mutex::default(),
        })
    }

    pub(crate) fn use_keys(&self, keys: &Arc<KeyRing>) {
        *self.keys.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(keys));
    }

    pub(crate) fn latest_guard(&self) -> Option<Arc<CommunityGuard>> {
        let keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        keys.as_ref()?.latest()
    }
}

/// 全部账号共用的一份，由宿主持有。
pub struct Library {
    root: PathBuf,
    usage: Mutex<Option<Arc<Usage>>>,
    accounts: Mutex<HashMap<PathBuf, Weak<Books>>>,
}

impl Library {
    /// 不访问磁盘。`root` 存放不属于某个账号的记录。
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            usage: Mutex::default(),
            accounts: Mutex::default(),
        }
    }

    /// 首次调用时读磁盘。
    pub(crate) fn usage(&self) -> io::Result<Arc<Usage>> {
        let mut usage = self.usage.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(usage) = &*usage {
            return Ok(Arc::clone(usage));
        }
        let opened = Arc::new(Usage::open(self.root.join(UPLOADED))?);
        *usage = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// 没有打开时读磁盘。
    pub(crate) fn books(&self, dir: &Path) -> io::Result<Arc<Books>> {
        let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        accounts.retain(|_, books| books.strong_count() > 0);
        if let Some(books) = accounts.get(dir).and_then(Weak::upgrade) {
            return Ok(books);
        }
        let books = Arc::new(Books::open(dir)?);
        accounts.insert(dir.to_owned(), Arc::downgrade(&books));
        Ok(books)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn one_directory_has_one_set_of_records_while_it_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(dir.path().to_owned());
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let first = library.books(&a).unwrap();
        assert!(Arc::ptr_eq(&first, &library.books(&a).unwrap()));
        assert!(!Arc::ptr_eq(&first, &library.books(&b).unwrap()));
        assert!(Arc::ptr_eq(
            &library.usage().unwrap(),
            &library.usage().unwrap()
        ));
    }
}
