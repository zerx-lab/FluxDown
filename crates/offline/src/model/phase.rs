//! 离线任务阶段 → 徽标文案键、颜色语义、进度条形态与筛选归属。

use fluxdown_protocol::OfflinePhase;

use crate::strings;

/// 颜色语义，与下载页任务状态色一一对应（具体颜色由视图按主题取）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhaseTone {
    /// 排队、判定区域：未开始传输。
    Queued,
    /// 下载 / 上传 / 归档：有进展。
    Active,
    Done,
    Failed,
    /// 已取消：不再变化，也不是错误。
    Stopped,
}

/// 进度条形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgressKind {
    /// 不显示进度条（只有阶段文字）。
    None,
    /// 按已下载量 / 总量填充，并显示百分比、速度与剩余时间：只有云端下载阶段。
    Determinate,
    /// 没有可靠的完成度（上传 / 归档）：显示流动的不确定进度。
    Indeterminate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhaseInfo {
    pub(crate) label_key: &'static str,
    pub(crate) tone: PhaseTone,
    pub(crate) progress: ProgressKind,
}

pub(crate) fn phase_info(phase: OfflinePhase) -> PhaseInfo {
    use ProgressKind as Bar;
    let (label_key, tone, progress) = match phase {
        OfflinePhase::Queued => (strings::PHASE_QUEUED, PhaseTone::Queued, Bar::None),
        OfflinePhase::Probing => (strings::PHASE_PROBING, PhaseTone::Queued, Bar::None),
        OfflinePhase::Fetching => (strings::PHASE_FETCHING, PhaseTone::Active, Bar::Determinate),
        OfflinePhase::Uploading => (
            strings::PHASE_UPLOADING,
            PhaseTone::Active,
            Bar::Indeterminate,
        ),
        OfflinePhase::Finalizing => (
            strings::PHASE_FINALIZING,
            PhaseTone::Active,
            Bar::Indeterminate,
        ),
        OfflinePhase::Done => (strings::PHASE_DONE, PhaseTone::Done, Bar::None),
        OfflinePhase::Failed => (strings::PHASE_FAILED, PhaseTone::Failed, Bar::None),
        OfflinePhase::Canceled => (strings::PHASE_CANCELED, PhaseTone::Stopped, Bar::None),
        // 未知阶段按进行中展示，轮询随之继续，直到云端给出已知的终态。
        OfflinePhase::Unknown => (strings::PHASE_UNKNOWN, PhaseTone::Active, Bar::None),
    };
    PhaseInfo {
        label_key,
        tone,
        progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [OfflinePhase; 9] = [
        OfflinePhase::Queued,
        OfflinePhase::Probing,
        OfflinePhase::Fetching,
        OfflinePhase::Uploading,
        OfflinePhase::Finalizing,
        OfflinePhase::Done,
        OfflinePhase::Failed,
        OfflinePhase::Canceled,
        OfflinePhase::Unknown,
    ];

    #[test]
    fn every_phase_has_a_distinct_label_except_none() {
        let mut keys: Vec<&str> = ALL.iter().map(|p| phase_info(*p).label_key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), ALL.len());
    }

    #[test]
    fn terminal_phases_never_show_progress() {
        for phase in ALL {
            if phase.is_terminal() {
                assert_eq!(phase_info(phase).progress, ProgressKind::None, "{phase:?}");
            }
        }
    }

    #[test]
    fn only_the_cloud_download_has_a_determinate_bar() {
        for phase in ALL {
            let determinate = phase_info(phase).progress == ProgressKind::Determinate;
            assert_eq!(determinate, phase == OfflinePhase::Fetching, "{phase:?}");
        }
        assert_eq!(
            phase_info(OfflinePhase::Uploading).progress,
            ProgressKind::Indeterminate
        );
        assert_eq!(
            phase_info(OfflinePhase::Finalizing).progress,
            ProgressKind::Indeterminate
        );
        assert_eq!(
            phase_info(OfflinePhase::Queued).progress,
            ProgressKind::None
        );
    }

    #[test]
    fn colour_semantics_match_the_download_page() {
        assert_eq!(phase_info(OfflinePhase::Done).tone, PhaseTone::Done);
        assert_eq!(phase_info(OfflinePhase::Failed).tone, PhaseTone::Failed);
        assert_eq!(phase_info(OfflinePhase::Queued).tone, PhaseTone::Queued);
        assert_eq!(phase_info(OfflinePhase::Probing).tone, PhaseTone::Queued);
        assert_eq!(phase_info(OfflinePhase::Fetching).tone, PhaseTone::Active);
        assert_eq!(phase_info(OfflinePhase::Canceled).tone, PhaseTone::Stopped);
    }

    #[test]
    fn unknown_phase_counts_as_unfinished() {
        assert!(!OfflinePhase::Unknown.is_terminal());
        assert_eq!(phase_info(OfflinePhase::Unknown).tone, PhaseTone::Active);
    }
}
