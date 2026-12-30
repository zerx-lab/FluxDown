//! worker 一轮运行的结果，以及把它落库、生成终态帧的唯一实现。
//!
//! worker 只发布文件并交回 [`WorkerOutcome`]；状态 3 / 4 由 manager 收尾时写入，
//! 因此暂停、删除与完成在 actor 里天然串行。

use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use super::download_terminal_error_message;
use crate::db::Db;
use crate::error::DbError;
use crate::error::DownloadError;
use crate::job::ProgressSender;
use crate::job::ProgressUpdate;

/// 状态 3 落库之后才能做的清理。持有的守卫随它一起释放。
pub(crate) struct AfterCommit {
    /// 成品路径的搬移租约：只需保持到状态 3 落库，不等清理结束。
    output_leases: Vec<Arc<Path>>,
    before_notify: bool,
    /// `Mutex` 只为让持有它的结构保持 `Sync`，从不加锁。
    cleanup: Mutex<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl AfterCommit {
    pub(crate) fn new(
        output_leases: Vec<Arc<Path>>,
        cleanup: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self {
            output_leases,
            before_notify: false,
            cleanup: Mutex::new(Box::pin(cleanup)),
        }
    }

    /// Recording receipts must be reconciled before completion hooks can move the output.
    pub(crate) fn recording(cleanup: impl Future<Output = ()> + Send + 'static) -> Self {
        let mut result = Self::new(Vec::new(), cleanup);
        result.before_notify = true;
        result
    }

    pub(crate) fn runs_before_notify(&self) -> bool {
        self.before_notify
    }

    /// 状态 3 已落库：成品可以被哈希、改名或交给插件。
    pub(crate) fn release_outputs(&mut self) {
        self.output_leases.clear();
    }

    pub(crate) async fn run(mut self) {
        self.release_outputs();
        self.cleanup
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .await;
    }
}

pub(crate) enum WorkerOutcome {
    /// 文件已发布，状态 3 尚未写。
    Completed(Completion),
    /// 终态已由 manager 在事务里提交（内容复用），只剩完成帧。
    Committed(Option<Box<ProgressUpdate>>),
    Failed(Failure),
    Cancelled,
    /// 用户取消了文件选择：任务转为暂停。
    #[cfg(feature = "bt")]
    SelectionCancelled,
    /// 种子已由另一任务管理：占位任务应删除。
    #[cfg(feature = "bt")]
    Duplicate {
        owner_id: String,
    },
}

pub(crate) struct Completion {
    pub(crate) frame: Box<ProgressUpdate>,
    pub(crate) after_commit: Option<AfterCommit>,
}

pub(crate) struct Failure {
    pub(crate) message: String,
    /// 字节已全部下载、只是校验未通过：进度应显示 100%。
    pub(crate) fully_downloaded: bool,
    /// 失败发生在哪条轨（仅 DASH 轨对）。
    pub(crate) failed_audio: Option<bool>,
    /// Terminal transfer meter, when a protocol tracks received and durable bytes separately.
    pub(crate) transfer_bytes: Option<i64>,
}

impl WorkerOutcome {
    /// 单文件协议的完成：`file_name` 为空表示名字没有变化。
    pub(crate) fn completed(task_id: String, total_bytes: i64, file_name: String) -> Self {
        Self::Completed(Completion {
            frame: Box::new(ProgressUpdate {
                task_id,
                downloaded_bytes: total_bytes,
                total_bytes,
                status: 3,
                file_name,
                ..Default::default()
            }),
            after_commit: None,
        })
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::Failed(Failure {
            message: message.into(),
            fully_downloaded: false,
            failed_audio: None,
            transfer_bytes: None,
        })
    }

    /// HTTP / HLS / DASH / FTP 的错误：附带传输层分类标签，供换路与自动重试判断。
    pub(crate) fn from_transfer_error(error: &DownloadError) -> Self {
        match error {
            DownloadError::Cancelled => Self::Cancelled,
            error => Self::Failed(Failure {
                message: download_terminal_error_message(error),
                fully_downloaded: matches!(error, DownloadError::ChecksumMismatch(_)),
                failed_audio: None,
                transfer_bytes: None,
            }),
        }
    }

    /// 其余协议（BT / eD2K）的错误：文案即错误本身。
    #[cfg(any(feature = "bt", feature = "ed2k", test))]
    pub(crate) fn from_error(error: &DownloadError) -> Self {
        match error {
            DownloadError::Cancelled => Self::Cancelled,
            #[cfg(feature = "bt")]
            DownloadError::SelectionCancelled => Self::SelectionCancelled,
            #[cfg(feature = "bt")]
            DownloadError::DuplicateTorrent { owner_id } => Self::Duplicate {
                owner_id: owner_id.clone(),
            },
            error => Self::failed(error.to_string()),
        }
    }

    pub(crate) fn failure_message(&self) -> Option<&str> {
        match self {
            Self::Failed(failure) => Some(&failure.message),
            _ => None,
        }
    }

    /// 写入终态。取消、重复种子与已提交的结果不写。
    pub(crate) fn persist<'a>(
        &'a self,
        db: &'a Db,
        task_id: &'a str,
    ) -> impl Future<Output = Result<(), DbError>> + Send + use<'a> {
        enum Terminal<'a> {
            Completed { received: i64, total: i64 },
            Failed(&'a str, Option<bool>),
        }
        let terminal = match self {
            Self::Completed(done) => {
                let received = done.frame.downloaded_bytes;
                // 大小始终未知时，收到多少就是多大。
                let total = match done.frame.total_bytes {
                    known if known > 0 => known,
                    _ => received,
                };
                Some(Terminal::Completed { received, total })
            }
            Self::Failed(failure) => Some(Terminal::Failed(
                failure.message.as_str(),
                failure.failed_audio,
            )),
            Self::Committed(_) | Self::Cancelled => None,
            #[cfg(feature = "bt")]
            Self::SelectionCancelled | Self::Duplicate { .. } => None,
        };
        async move {
            match terminal {
                Some(Terminal::Completed { received, total }) => {
                    db.complete_task(task_id, received, total).await?;
                    crate::landed_output::forget(db, task_id).await;
                    Ok(())
                }
                Some(Terminal::Failed(message, Some(audio))) => {
                    db.record_dash_failure(task_id, message, audio).await
                }
                Some(Terminal::Failed(message, None)) => {
                    db.update_task_status(task_id, 4, message).await
                }
                None => Ok(()),
            }
        }
    }

    /// 终态落库后要发布的帧，以及随后的清理。
    pub(crate) async fn into_frame(
        self,
        db: &Db,
        task_id: &str,
    ) -> (Option<Box<ProgressUpdate>>, Option<AfterCommit>) {
        match self {
            Self::Completed(done) => (Some(done.frame), done.after_commit),
            Self::Committed(frame) => (frame, None),
            Self::Failed(failure) => (Some(failure.into_frame(db, task_id).await), None),
            Self::Cancelled => (None, None),
            #[cfg(feature = "bt")]
            Self::SelectionCancelled | Self::Duplicate { .. } => (None, None),
        }
    }

    /// 脱离 [`crate::download_manager::DownloadManager`] 单独运行下载器时的收尾。
    pub(crate) async fn commit_standalone(
        self,
        db: &Db,
        task_id: &str,
        progress_tx: &ProgressSender,
    ) {
        if let Err(error) = self.persist(db, task_id).await {
            crate::logger::report_error("download", "persist terminal status", &error);
        }
        let (frame, mut after_commit) = self.into_frame(db, task_id).await;
        if after_commit
            .as_ref()
            .is_some_and(AfterCommit::runs_before_notify)
            && let Some(cleanup) = after_commit.take()
        {
            cleanup.run().await;
        }
        if let Some(frame) = frame {
            publish(progress_tx, *frame).await;
        }
        if let Some(cleanup) = after_commit {
            cleanup.run().await;
        }
    }
}

impl Failure {
    /// 失败帧沿用库里的进度，界面不会跳回 0%。
    async fn into_frame(self, db: &Db, task_id: &str) -> Box<ProgressUpdate> {
        let (downloaded_bytes, total_bytes) = match db.load_task_by_id(task_id).await {
            Ok(Some(task)) if self.fully_downloaded => (task.total_bytes, task.total_bytes),
            Ok(Some(task)) => (task.downloaded_bytes, task.total_bytes),
            Ok(None) => (0, 0),
            Err(error) => {
                crate::logger::report_warning("download", "read progress after failure", &error);
                (0, 0)
            }
        };
        Box::new(ProgressUpdate {
            task_id: task_id.to_owned(),
            downloaded_bytes,
            total_bytes,
            status: 4,
            transfer_bytes: self.transfer_bytes,
            error_message: self.message,
            ..Default::default()
        })
    }
}

pub(crate) async fn publish(progress_tx: &ProgressSender, frame: ProgressUpdate) {
    if progress_tx.send(frame).await.is_err() {
        // 接收方随 actor / 预览生命周期退出，不再需要此一次性通知。
        tracing::debug!("download progress receiver closed");
    }
}

pub(crate) fn existing_file_frame(
    task_id: &str,
    size: i64,
    file_name: String,
    save_dir: String,
) -> Box<ProgressUpdate> {
    Box::new(ProgressUpdate {
        task_id: task_id.to_owned(),
        downloaded_bytes: size,
        // An existing file adds its size, not network traffic.
        download_baseline: Some(size),
        total_bytes: size,
        status: 3,
        file_name,
        save_dir,
        ..Default::default()
    })
}

/// 认领已核对的同名文件：manager 已在事务里提交完成态。
pub(crate) fn adopted(
    task_id: &str,
    size: i64,
    file_name: String,
    save_dir: String,
) -> WorkerOutcome {
    WorkerOutcome::Committed(Some(existing_file_frame(
        task_id, size, file_name, save_dir,
    )))
}
