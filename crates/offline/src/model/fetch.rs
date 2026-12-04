//! 取回对话框与取回结果：文件行、勾选、请求参数、结果汇总。

use std::collections::HashSet;

use fluxdown_protocol::{ErrorReason, OfflineFetchParams, OfflineFetchResultDto, OfflineFileDto};

use super::{errors, text};

/// 文件在云端 / 本机的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileState {
    /// 还没归档到云端存储，不能取回。
    NotReady,
    Ready,
    /// 已取回到本机且本机任务仍在。
    Fetched,
}

/// 对话框里的一行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileRow {
    pub(crate) idx: u32,
    /// 已清掉控制字符与双向覆盖符的相对路径。
    pub(crate) path: String,
    pub(crate) size: u64,
    pub(crate) state: FileState,
}

impl FileRow {
    /// 能不能勾选：已取回的可以再勾（云端按「已有」跳过），未归档的不行。
    pub(crate) fn selectable(&self) -> bool {
        self.state != FileState::NotReady
    }
}

pub(crate) fn file_rows(files: &[OfflineFileDto]) -> Vec<FileRow> {
    files
        .iter()
        .map(|file| FileRow {
            idx: file.idx,
            path: text::sanitize(&file.path),
            size: file.size,
            state: if !file.ready {
                FileState::NotReady
            } else if file.local_task_id.is_some() {
                FileState::Fetched
            } else {
                FileState::Ready
            },
        })
        .collect()
}

/// 默认勾选：可取回且还没取回的文件。
pub(crate) fn default_selection(rows: &[FileRow]) -> HashSet<u32> {
    rows.iter()
        .filter(|row| row.state == FileState::Ready)
        .map(|row| row.idx)
        .collect()
}

pub(crate) fn select_all(rows: &[FileRow]) -> HashSet<u32> {
    rows.iter()
        .filter(|row| row.selectable())
        .map(|row| row.idx)
        .collect()
}

/// 勾选摘要。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SelectionSummary {
    pub(crate) count: usize,
    pub(crate) bytes: u64,
}

pub(crate) fn summarize(rows: &[FileRow], selected: &HashSet<u32>) -> SelectionSummary {
    rows.iter()
        .filter(|row| row.selectable() && selected.contains(&row.idx))
        .fold(SelectionSummary::default(), |summary, row| {
            SelectionSummary {
                count: summary.count + 1,
                bytes: summary.bytes.saturating_add(row.size),
            }
        })
}

/// 总体积（用于「共 N 个文件 · 大小」）。
pub(crate) fn total_bytes(rows: &[FileRow]) -> u64 {
    rows.iter().fold(0, |sum, row| sum.saturating_add(row.size))
}

/// 取回请求：显式列出勾选的文件序号（升序），保存目录为空表示默认下载目录。
pub(crate) fn fetch_params(
    task_id: &str,
    rows: &[FileRow],
    selected: &HashSet<u32>,
    save_dir: Option<&str>,
) -> OfflineFetchParams {
    let mut files: Vec<u32> = rows
        .iter()
        .filter(|row| row.selectable() && selected.contains(&row.idx))
        .map(|row| row.idx)
        .collect();
    files.sort_unstable();
    files.dedup();
    OfflineFetchParams {
        task_id: task_id.to_owned(),
        files,
        save_dir: save_dir.map(str::to_owned).filter(|dir| !dir.is_empty()),
    }
}

/// 取回结果汇总。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FetchSummary {
    /// 本次新建的本机任务数。
    pub(crate) started: usize,
    /// 已取回过、本机任务仍在而跳过的文件数。
    pub(crate) existing: u32,
    pub(crate) failed: u32,
    pub(crate) failure: Option<ErrorReason>,
}

pub(crate) fn fetch_summary(result: &OfflineFetchResultDto) -> FetchSummary {
    FetchSummary {
        started: result.task_ids.len(),
        existing: result.existing,
        failed: result.failed,
        failure: result.failure,
    }
}

impl FetchSummary {
    /// 第一个失败文件的原因文案键（有 `failed` 且云端给了原因时）。
    pub(crate) fn failure_key(&self) -> Option<&'static str> {
        if self.failed == 0 {
            return None;
        }
        Some(
            self.failure
                .and_then(errors::reason_key)
                .unwrap_or(crate::strings::ACTION_FAILED),
        )
    }

    /// 全部失败（一个也没建出来）。
    pub(crate) fn all_failed(&self) -> bool {
        self.started == 0 && self.existing == 0 && self.failed > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(idx: u32, path: &str, size: u64, ready: bool, local: Option<&str>) -> OfflineFileDto {
        OfflineFileDto {
            idx,
            path: path.to_owned(),
            size,
            ready,
            local_task_id: local.map(str::to_owned),
        }
    }

    fn rows() -> Vec<FileRow> {
        file_rows(&[
            file(0, "a/one.mkv", 3_000_000_000, true, None),
            file(1, "a/two.mkv", 10, true, Some("local-1")),
            file(2, "a/three.nfo", 5, false, None),
            file(3, "ev\u{202E}il\n.txt", 0, true, None),
        ])
    }

    #[test]
    fn states_come_from_ready_and_local_task() {
        let rows = rows();
        assert_eq!(rows[0].state, FileState::Ready);
        assert_eq!(rows[1].state, FileState::Fetched);
        assert_eq!(rows[2].state, FileState::NotReady);
        assert_eq!(rows[3].path, "evil .txt");
    }

    #[test]
    fn default_selection_skips_fetched_and_unready_files() {
        let picked = default_selection(&rows());
        assert_eq!(picked, [0, 3].into());
        assert_eq!(select_all(&rows()), [0, 1, 3].into());
    }

    #[test]
    fn summary_counts_only_selectable_selected_rows() {
        let rows = rows();
        let selected: HashSet<u32> = [0, 2, 3, 99].into();
        let summary = summarize(&rows, &selected);
        // 2 未归档、99 不存在，都不计入。
        assert_eq!(summary.count, 2);
        assert_eq!(summary.bytes, 3_000_000_000);
        assert_eq!(total_bytes(&rows), 3_000_000_015);
        assert_eq!(
            summarize(&rows, &HashSet::new()),
            SelectionSummary::default()
        );
    }

    #[test]
    fn summary_saturates_instead_of_overflowing() {
        let rows = file_rows(&[
            file(0, "a", u64::MAX, true, None),
            file(1, "b", u64::MAX, true, None),
        ]);
        assert_eq!(total_bytes(&rows), u64::MAX);
        assert_eq!(summarize(&rows, &[0, 1].into()).bytes, u64::MAX);
    }

    #[test]
    fn params_list_selected_indices_sorted_and_normalise_the_directory() {
        let rows = rows();
        let params = fetch_params("t1", &rows, &[3, 0, 2].into(), Some("/data/dl"));
        assert_eq!(params.task_id, "t1");
        assert_eq!(params.files, [0, 3]);
        assert_eq!(params.save_dir.as_deref(), Some("/data/dl"));
        assert_eq!(
            fetch_params("t1", &rows, &[0].into(), Some("")).save_dir,
            None
        );
        assert_eq!(fetch_params("t1", &rows, &[0].into(), None).save_dir, None);
    }

    #[test]
    fn summary_reports_started_existing_and_failures() {
        let result = OfflineFetchResultDto {
            task_ids: vec!["a".to_owned(), "b".to_owned()],
            existing: 1,
            failed: 0,
            failure: None,
        };
        let summary = fetch_summary(&result);
        assert_eq!(
            (summary.started, summary.existing, summary.failed),
            (2, 1, 0)
        );
        assert_eq!(summary.failure_key(), None);
        assert!(!summary.all_failed());

        let failed = fetch_summary(&OfflineFetchResultDto {
            task_ids: Vec::new(),
            existing: 0,
            failed: 3,
            failure: Some(ErrorReason::OfflineDeliveryUnavailable),
        });
        assert!(failed.all_failed());
        assert_eq!(
            failed.failure_key(),
            Some(crate::strings::ERROR_DELIVERY_UNAVAILABLE)
        );
        // 云端没给原因：通用失败。
        let unknown = fetch_summary(&OfflineFetchResultDto {
            failed: 1,
            ..OfflineFetchResultDto::default()
        });
        assert_eq!(unknown.failure_key(), Some(crate::strings::ACTION_FAILED));
    }
}
