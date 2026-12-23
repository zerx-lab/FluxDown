//! 启动时清理 BT 暂存目录：逐个目录枚举，网络盘可能很慢，因此不在 actor 内等待。

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::bt_downloader;
use crate::db::Db;
use crate::logger::log_info;

/// 启动清理当前占着哪个任务的暂存目录；空串 = 没有。
///
/// worker 先把任务写成运行中再等 [`Self::released`]，清理先占用再核对任务状态：两边交错时，
/// 要么清理看到任务在运行而放弃，要么 worker 等到它删完。按任务互斥，慢盘只挡住它自己的任务。
///
/// 搬移与改目录会带上暂存目录：开始前用 [`Self::reserve`] 让清理不再碰它。
#[derive(Clone)]
pub(super) struct StageGate {
    claimed: Arc<watch::Sender<String>>,
    reserved: Arc<Mutex<HashSet<String>>>,
    stop: CancellationToken,
}

impl Default for StageGate {
    fn default() -> Self {
        Self {
            claimed: Arc::new(watch::Sender::new(String::new())),
            reserved: Arc::default(),
            stop: CancellationToken::new(),
        }
    }
}

impl StageGate {
    /// 占用任务的暂存目录；已被 [`Self::reserve`] 或引擎正在停机时返回 `None`。
    pub(super) fn claim(&self, task_id: &str) -> Option<StageClaim<'_>> {
        let reserved = self.reserved.lock().unwrap_or_else(PoisonError::into_inner);
        if reserved.contains(task_id) || self.stop.is_cancelled() {
            return None;
        }
        self.claimed.send_replace(task_id.to_owned());
        Some(StageClaim(self))
    }

    /// 本次运行内不再清理这个任务的暂存目录。返回 `false` 表示清理正在删它，稍后再试。
    pub(super) fn reserve(&self, task_id: &str) -> bool {
        let mut reserved = self.reserved.lock().unwrap_or_else(PoisonError::into_inner);
        reserved.insert(task_id.to_owned());
        *self.claimed.borrow() != task_id
    }

    /// 停机：清理不再删除，正在进行的内容比较立即退出。
    pub(super) fn close(&self) {
        self.stop.cancel();
    }

    /// 等清理放开这个任务的暂存目录。
    pub(super) async fn released(&self, task_id: &str) {
        let mut claimed = self.claimed.subscribe();
        if claimed.wait_for(|id| id != task_id).await.is_err() {
            tracing::debug!(task_id, "staging gate closed");
        }
    }
}

pub(super) struct StageClaim<'a>(&'a StageGate);

impl Drop for StageClaim<'_> {
    fn drop(&mut self) {
        self.0.claimed.send_replace(String::new());
    }
}

/// 清掉没有真实数据、或已完成且内容都已落位的暂存目录。此时引擎已在运行：先发现目录、再查
/// 任务，新任务的行总早于它的暂存目录写入，不会被误认成孤儿；正在运行的任务一律不动。
pub(super) async fn remove_stale_stage_dirs(db: Db, gate: StageGate, save_dirs: HashSet<String>) {
    for save_dir in save_dirs {
        let mut entries = match tokio::fs::read_dir(&save_dir).await {
            Ok(entries) => entries,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    crate::logger::report_warning(
                        "download-manager",
                        "open startup staging directory",
                        &error,
                    );
                }
                continue;
            }
        };
        while !gate.stop.is_cancelled() {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(error) => {
                    crate::logger::report_warning(
                        "download-manager",
                        "enumerate startup staging directory",
                        &error,
                    );
                    break;
                }
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(task_id) = name.strip_prefix(bt_downloader::BT_STAGE_PREFIX) {
                remove_if_stale(&db, &gate, task_id, &entry.path()).await;
            }
        }
    }
}

/// 必须递归：多文件种子的数据在子目录里，Windows 上子目录自身长度为 0。查不出时按有数据处理。
async fn has_real_data(path: &Path) -> bool {
    let stage = path.to_owned();
    match tokio::task::spawn_blocking(move || bt_downloader::stage_dir_has_real_data(&stage)).await
    {
        Ok(has_data) => has_data,
        Err(error) => {
            crate::logger::report_warning(
                "download-manager",
                "inspect startup staging directory",
                &error,
            );
            true
        }
    }
}

/// 两个普通文件的内容是否完全相同；`cancel` 触发时报错退出。
fn same_content(left: &Path, right: &Path, cancel: &CancellationToken) -> std::io::Result<bool> {
    const BUFFER: usize = 256 * 1024;
    let mut left = BufReader::with_capacity(BUFFER, std::fs::File::open(left)?);
    let mut right = BufReader::with_capacity(BUFFER, std::fs::File::open(right)?);
    loop {
        if cancel.is_cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let (a, b) = (left.fill_buf()?, right.fill_buf()?);
        let shared = a.len().min(b.len());
        if shared == 0 {
            return Ok(a.len() == b.len());
        }
        if a.get(..shared) != b.get(..shared) {
            return Ok(false);
        }
        left.consume(shared);
        right.consume(shared);
    }
}

/// 平铺发布写在暂存根下的卷标记，不是下载内容。
fn is_storage_anchor(relative: &Path, len: u64) -> bool {
    len == 16
        && relative
            .to_str()
            .and_then(|name| name.strip_prefix(crate::naming::FLAT_STORAGE_ANCHOR))
            .and_then(|name| name.strip_prefix('-'))
            .is_some_and(|token| uuid::Uuid::parse_str(token).is_ok())
}

/// 暂存目录里的内容是否都只是已落位文件的副本：保存目录或成品目录的对应位置有内容相同的
/// 文件。同名同长不够，等长分卷可能属于别的任务。先比长度，缺一个就不必读大文件。
fn all_landed(
    stage: &Path,
    save_dir: &Path,
    product: &Path,
    cancel: &CancellationToken,
) -> std::io::Result<bool> {
    let padding = stage.join(".pad");
    let mut pending = vec![stage.to_path_buf()];
    let mut copies: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    while let Some(path) = pending.pop() {
        if path == padding {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            for child in std::fs::read_dir(&path)? {
                pending.push(child?.path());
            }
            continue;
        }
        let relative = path.strip_prefix(stage).map_err(std::io::Error::other)?;
        if metadata.is_file() && is_storage_anchor(relative, metadata.len()) {
            continue;
        }
        let targets: Vec<PathBuf> = [save_dir, product]
            .into_iter()
            .map(|base| base.join(relative))
            .filter(|target| {
                std::fs::metadata(target)
                    .is_ok_and(|found| found.is_file() && found.len() == metadata.len())
            })
            .collect();
        if !metadata.is_file() || targets.is_empty() {
            return Ok(false);
        }
        copies.push((path, targets));
    }
    for (path, targets) in copies {
        let mut landed = false;
        for target in targets {
            if same_content(&path, &target, cancel)? {
                landed = true;
                break;
            }
        }
        if !landed {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 已完成任务的暂存目录是否只剩已落位文件的副本。旧版本先记完成再搬文件，剩下的可能是唯一
/// 一份，也可能是未选文件的边界字节，分不清时按没落位处理。
async fn holds_only_copies(gate: &StageGate, path: &Path, save_dir: &str, file_name: &str) -> bool {
    if file_name.is_empty() {
        return false;
    }
    let stage = path.to_owned();
    let save_dir = PathBuf::from(save_dir);
    let product = save_dir.join(file_name);
    // 引擎停机，或本任务随运行时被丢弃时，让比较立即退出。
    let cancel = gate.stop.child_token();
    let _stop = cancel.clone().drop_guard();
    let checked =
        tokio::task::spawn_blocking(move || all_landed(&stage, &save_dir, &product, &cancel)).await;
    match checked.unwrap_or_else(|error| Err(std::io::Error::other(error))) {
        Ok(landed) => landed,
        Err(error) => {
            crate::logger::report_warning(
                "download-manager",
                "compare staging directory with the finished files",
                &error,
            );
            false
        }
    }
}

/// 决定能否删除暂存目录的任务事实：状态、保存目录、成品名。
fn stage_owner(task: Option<crate::model::TaskInfo>) -> Option<(i32, String, String)> {
    task.map(|task| (task.status, task.save_dir, task.file_name))
}

async fn remove_if_stale(db: &Db, gate: &StageGate, task_id: &str, path: &Path) {
    let owner = match db.load_task_by_id(task_id).await {
        Ok(task) => stage_owner(task),
        Err(error) => {
            crate::logger::report_warning("download-manager", "look up staging owner", &error);
            return;
        }
    };
    let status = owner.as_ref().map(|(status, _, _)| *status);
    // 仅删记录会有意留下暂存数据；只清空壳，不删除用户保留的内容。
    // 已完成：真实数据已搬走，剩下的是占位文件或没删掉的副本；搬移只成功一部分时必须保留。
    // 暂停 / 失败：只有预分配空文件的目录没有续传价值。
    if !matches!(status, None | Some(2..=4)) {
        return;
    }
    let has_data = has_real_data(path).await;
    let landed = match &owner {
        Some((3, save_dir, file_name)) if has_data => {
            holds_only_copies(gate, path, save_dir, file_name).await
        }
        _ => false,
    };
    if has_data && !landed {
        log_info!(
            "[manager] startup cleanup: keeping staging dir {} (status={:?}, has data)",
            path.display(),
            status
        );
        return;
    }
    // 检查内容在慢盘上可能很久，其间任务可能已恢复、写入数据甚至又被暂停：占用后重新
    // 核对状态与内容，再删。
    let Some(_claim) = gate.claim(task_id) else {
        return;
    };
    match db.load_task_by_id(task_id).await {
        Ok(task) => {
            if stage_owner(task) != owner {
                return;
            }
        }
        Err(error) => {
            crate::logger::report_warning("download-manager", "recheck staging owner", &error);
            return;
        }
    }
    // 改目录与搬移都先在目标位置建空的暂存目录，建之前已写下日志；没做完的要靠它续搬。
    for journal in [
        crate::task_edit::storage::MovePlan::journal_key(task_id),
        crate::bt_move::journal_key(task_id),
    ] {
        match db.get_config(&journal).await {
            Ok(None) => {}
            Ok(Some(_)) => return,
            Err(error) => {
                crate::logger::report_warning("download-manager", "check unfinished move", &error);
                return;
            }
        }
    }
    // 搬移存储会先在目标位置建一个空的暂存目录。
    if db.is_bt_move_path(path).await || (!landed && has_real_data(path).await) {
        return;
    }
    log_info!(
        "[manager] startup cleanup: removing stale staging dir {} (status={:?})",
        path.display(),
        status
    );
    if let Err(error) = tokio::fs::remove_dir_all(path).await {
        log_info!(
            "[manager] startup cleanup: failed to remove staging dir {}: {}",
            path.display(),
            error
        );
    }
}
