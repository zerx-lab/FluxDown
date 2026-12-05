//! 任务图标的选择：BT 文件夹、单文件、尚未知道内容的来源。

use fluxdown_protocol::{OfflineSourceKind, OfflineTaskDto};

/// 任务行 / 卡片上的图标类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IconKind {
    /// 多文件任务（BT 文件夹）。
    Folder,
    /// 单个文件：按任务名取文件格式图标。
    File,
    /// 还不知道内容（磁力在取元数据、没有名字）或失败：来源图标。
    Source(OfflineSourceKind),
}

pub(crate) fn icon_kind(task: &OfflineTaskDto) -> IconKind {
    if task.file_count > 1 {
        return IconKind::Folder;
    }
    let named = !task.name.trim().is_empty();
    if named && (task.file_count == 1 || task.source.kind == OfflineSourceKind::Http) {
        IconKind::File
    } else {
        IconKind::Source(task.source.kind)
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::OfflinePhase;

    use super::*;

    fn task(kind: &str, name: &str, file_count: u32, phase: OfflinePhase) -> OfflineTaskDto {
        serde_json::from_value(serde_json::json!({
            "id": "t",
            "name": name,
            "source": {"kind": kind},
            "phase": serde_json::to_value(phase).unwrap(),
            "fileCount": file_count,
            "createdAt": "2026-12-04T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn many_files_make_a_folder() {
        for count in [2, 3, 5000, u32::MAX] {
            let magnet = task("magnet", "Show", count, OfflinePhase::Done);
            assert_eq!(icon_kind(&magnet), IconKind::Folder, "{count}");
        }
        // 云端还在取元数据时已登记多个文件也是文件夹；失败的也是。
        let torrent = task("torrent", "Show", 2, OfflinePhase::Failed);
        assert_eq!(icon_kind(&torrent), IconKind::Folder);
    }

    #[test]
    fn single_file_uses_the_file_icon() {
        let magnet = task("magnet", "movie.mkv", 1, OfflinePhase::Done);
        assert_eq!(icon_kind(&magnet), IconKind::File);
        // 没有名字时不能按扩展名取图标。
        let unnamed = task("magnet", "  ", 1, OfflinePhase::Done);
        assert_eq!(
            icon_kind(&unnamed),
            IconKind::Source(OfflineSourceKind::Magnet)
        );
    }

    #[test]
    fn http_sources_are_files_even_before_the_manifest_arrives() {
        let http = task("http", "setup.exe", 0, OfflinePhase::Fetching);
        assert_eq!(icon_kind(&http), IconKind::File);
        let unnamed = task("http", "", 0, OfflinePhase::Queued);
        assert_eq!(
            icon_kind(&unnamed),
            IconKind::Source(OfflineSourceKind::Http)
        );
    }

    #[test]
    fn magnets_without_a_manifest_show_the_source_icon() {
        let fetching_metadata = task("magnet", "magnet-name", 0, OfflinePhase::Probing);
        assert_eq!(
            icon_kind(&fetching_metadata),
            IconKind::Source(OfflineSourceKind::Magnet)
        );
        let torrent = task("torrent", "a.torrent", 0, OfflinePhase::Failed);
        assert_eq!(
            icon_kind(&torrent),
            IconKind::Source(OfflineSourceKind::Torrent)
        );
        let unknown = task("whatever", "x", 0, OfflinePhase::Queued);
        assert_eq!(
            icon_kind(&unknown),
            IconKind::Source(OfflineSourceKind::Unknown)
        );
    }
}
