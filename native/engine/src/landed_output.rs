//! 已落名、还没记成完成的成品。
//!
//! 落名之后还可能有很长的收尾：转封装、插件后处理、跨盘移入分类目录。这期间被强杀，残片和
//! 检查点都已不在，恢复时只能整份重下，旧成品则没人认领。收尾开始前记下成品的位置与大小，
//! 恢复时据此直接接着收尾；完成状态落库后删除。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::{Db, LANDED_OUTPUT_PREFIX};
use crate::error::DownloadError;
use crate::job::DownloadParams;

#[derive(Serialize, Deserialize)]
struct Record {
    dir: String,
    name: String,
    size: u64,
    /// 记录时任务行里的文件名。之后被用户改过，旧成品就不再是要的那份。
    row_name: String,
}

/// 上次落名的成品，文件仍在原处且大小未变。
pub(crate) struct Landed {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) size: i64,
    pub(crate) total: i64,
}

fn key(task_id: &str) -> String {
    format!("{LANDED_OUTPUT_PREFIX}{task_id}")
}

/// 开始长收尾之前调用；成品换了位置或名字后再调一次。记不下来只影响强杀后的恢复。
pub(crate) async fn note(p: &DownloadParams, path: &Path) {
    let (Some(dir), Some(name)) = (
        path.parent().and_then(Path::to_str),
        path.file_name().and_then(|name| name.to_str()),
    ) else {
        return;
    };
    let result = async {
        let Some(row) = p.db.load_task_by_id(&p.task_id).await? else {
            return Ok(());
        };
        let record = Record {
            row_name: row.file_name,
            dir: dir.to_owned(),
            name: name.to_owned(),
            size: tokio::fs::metadata(path).await?.len(),
        };
        let text = serde_json::to_string(&record).map_err(std::io::Error::other)?;
        p.db.set_config(&key(&p.task_id), &text).await?;
        Ok::<_, DownloadError>(())
    };
    if let Err(error) = result.await {
        crate::logger::report_warning("landed-output", "record finished file", &error);
    }
}

pub(crate) async fn forget(db: &Db, task_id: &str) {
    if let Err(error) = db.delete_config(&key(task_id)).await {
        crate::logger::report_warning("landed-output", "clear finished file record", &error);
    }
}

/// 本任务上次落名、可以直接接着收尾的成品。
///
/// # Errors
///
/// 读库失败，或成品所在目录读不了（不能当成文件没了而重下）。
pub(crate) async fn find(p: &DownloadParams) -> Result<Option<Landed>, DownloadError> {
    let Some(text) = p.db.get_config(&key(&p.task_id)).await? else {
        return Ok(None);
    };
    let record = match serde_json::from_str::<Record>(&text) {
        Ok(record) if !p.db.task_source_changed(&p.task_id).await? => record,
        // 换过链接：旧成品不属于新地址。
        _ => {
            forget(&p.db, &p.task_id).await;
            return Ok(None);
        }
    };
    let Some(row) = p.db.load_task_by_id(&p.task_id).await? else {
        return Ok(None);
    };
    if Path::new(&record.dir) != Path::new(&p.save_dir) || record.row_name != row.file_name {
        return Ok(None);
    }
    let path = Path::new(&record.dir).join(&record.name);
    if crate::output::existing_len(&path).await? != Some(record.size) {
        return Ok(None);
    }
    let size = i64::try_from(record.size).unwrap_or(i64::MAX);
    // 音视频分开保存的任务，总大小含音轨。
    let separate = !p.db.load_task_artifacts(&p.task_id).await?.is_empty();
    Ok(Some(Landed {
        name: record.name,
        path,
        size,
        total: if separate {
            size.max(row.downloaded_bytes)
        } else {
            size
        },
    }))
}
