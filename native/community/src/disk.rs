//! 访问用户的文件。它们可能在断开的网络磁盘上，调用此时可以一直不返回。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::OwnedMutexGuard;

/// 休眠的硬盘通常在此之前转起来。
const LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });

/// 等过了时限、至今没有返回的访问，以及它们所在的目录。
static UNANSWERED: Mutex<Vec<(u64, PathBuf)>> = Mutex::new(Vec::new());

fn unanswered() -> MutexGuard<'static, Vec<(u64, PathBuf)>> {
    UNANSWERED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一次访问的结局；`true` = 已经返回。
struct Access {
    id: u64,
    returned: Arc<Mutex<bool>>,
}

impl Drop for Access {
    fn drop(&mut self) {
        let mut returned = self.returned.lock().unwrap_or_else(PoisonError::into_inner);
        *returned = true;
        unanswered().retain(|(id, _)| *id != self.id);
    }
}

/// 在阻塞线程上访问 `dir` 里的文件。超过时限为 `None`；它返回之前，同一目录的访问立即得到
/// `None`，因此断开的磁盘不会占住越来越多的线程。
///
/// `work` 不得持有节点，否则节点要等它返回才能关闭。
pub(crate) async fn access<T: Send + 'static>(
    dir: &Path,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if unanswered().iter().any(|(_, stuck)| stuck == dir) {
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let returned = Arc::new(Mutex::new(false));
    let running = Access {
        id,
        returned: Arc::clone(&returned),
    };
    let task = tokio::task::spawn_blocking(move || {
        let _running = running;
        work()
    });
    match tokio::time::timeout(LIMIT, task).await {
        Ok(done) => done
            .inspect_err(|error| tracing::warn!(%error, "a disk task failed"))
            .ok(),
        Err(_) => {
            tracing::warn!("a disk with shared files does not answer");
            let returned = returned.lock().unwrap_or_else(PoisonError::into_inner);
            if !*returned {
                unanswered().push((id, dir.to_owned()));
            }
            None
        }
    }
}

/// 轮到从头到尾读 `dir` 里的一个文件，这没有时限。
///
/// 返回值交给读文件的线程持有：磁盘没有应答时，同一目录的其余文件等它返回，不会各占一个线程，
/// 恢复之后也不会一起读。
pub(crate) async fn turn(dir: &Path) -> OwnedMutexGuard<()> {
    static TURNS: Mutex<BTreeMap<PathBuf, Weak<tokio::sync::Mutex<()>>>> =
        Mutex::new(BTreeMap::new());
    let turn = {
        let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| turn.strong_count() > 0);
        let known = turns.get(dir).and_then(Weak::upgrade);
        known.unwrap_or_else(|| {
            let fresh = Arc::default();
            turns.insert(dir.to_owned(), Arc::downgrade(&fresh));
            fresh
        })
    };
    turn.lock_owned().await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    #[tokio::test]
    async fn an_unanswered_disk_is_asked_again_only_after_it_returned() {
        let (dir, other) = (Path::new("/unanswered/a"), Path::new("/unanswered/b"));
        let (release, released) = mpsc::channel::<()>();
        assert_eq!(access(dir, move || released.recv().is_err()).await, None);
        let started = Instant::now();
        assert_eq!(access(dir, || 1).await, None);
        assert!(started.elapsed() < LIMIT / 2, "it does not wait again");
        assert_eq!(access(other, || 2).await, Some(2));
        drop(release);
        while access(dir, || 3).await.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}
